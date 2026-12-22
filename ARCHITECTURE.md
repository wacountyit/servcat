# Architecture

This document describes how ServCat's backend is put together: the crate
map, the data model, the request lifecycle for a service request, the
authentication design, and the Docker deployment topology. For setup
instructions see [README.md](README.md); for the production hardening
checklist see [SECURITY.md](SECURITY.md).

## Goals

- Be a thin, configurable front end for an existing ticketing system
  (Jira, GLPI, Freshservice, or a generic webhook), not a ticketing system
  in its own right.
- Let an admin change what a catalog item asks, who approves it, and where
  it's filed, without a code change or redeploy: workflows and field
  mappings are data (JSON in the database), not code.
- Keep side effects (database writes, approver notification, ticket
  queueing) in one place (`server::orchestrator`) so the actual decision
  logic (`workflow-engine`) stays a pure, trivially-testable function of
  "current state + an answer" to "next state."

## Crate map

```
crates/
|-- model/             Shared domain types (User, WorkflowDefinition, ...)
|-- db/                sqlx/MariaDB pool + migrations + repositories
|-- workflow-engine/   Pure, synchronous graph interpreter (no I/O)
|-- connectors/        TicketConnector trait + Jira/GLPI/Freshservice/Webhook + field-mapping templates
|-- approvals/         Approver resolution, notification, expiry polling
`-- server/            Axum API: auth, routes, and the orchestrator that
                        wires the engine to connectors/approvals/db
```

- **`model`**: plain data types shared by every other crate (`User`,
  `Department`, `WorkflowDefinition`, `WorkflowInstance`, `Ticket`,
  `PendingApproval`, `OrgSettings`, ...), plus their `sqlx::FromRow` impls.
  No I/O, no business logic. This is what keeps the on-disk (JSON/SQL)
  shape and the in-memory shape from drifting apart across crates.
- **`db`**: one repository module per aggregate
  (`repositories::{users,departments,catalog,workflow_definitions,
  instances,approvals,tickets,audit,org_settings}`), each just a thin,
  parameterized-SQL wrapper around `sqlx`. `connect_and_migrate` opens the
  pool and runs `sqlx::migrate!("../../migrations")`, which embeds the
  migration SQL into the compiled binary at build time (nothing is read
  from disk at runtime for migrations).
- **`workflow-engine`**: interprets a `WorkflowDefinition` (a graph of
  `Step`s: `Question`, `Branch`, `WaitForApproval`, `SubmitTicket`, `End`)
  against a `WorkflowInstance`'s current state and a new answer, and
  returns an `Outcome` (`AwaitingAnswer`, `AwaitingApproval`,
  `ReadyToSubmitTicket`, `Finished`). It performs no I/O and knows nothing
  about the database, HTTP, or connectors, which is what makes
  `crates/workflow-engine/src/lib.rs`'s tests run with no setup at all.
- **`connectors`**: the `TicketConnector` trait plus one implementation per
  target system (`jira.rs`, `glpi.rs`, `freshservice.rs`, `webhook.rs`), the
  field-mapping renderer (`field_mapping.rs`), which renders each target
  field's Tera template against the collected answers, the requester's
  profile, and instance metadata, and `ticket_body.rs`, which writes the
  labelled ticket text into each target's body field in its own format.
- **`approvals`**: resolves an `ApproverResolution` (`Static`,
  `ManagerOfRequester`, `RoleInDepartment`) to a concrete user id, creates
  the `PendingApproval` row, notifies the approver (by email when SMTP is set up), and
  polls for expired approvals on a timer (`spawn_expiry_poller`).
- **`server`**: the Axum application. `routes/` holds the JSON API, one
  module per resource, nested under `/api` in `routes::build_router`;
  `auth.rs` and `sso.rs` (top-level, not under `routes/`) hold the actual
  token/session/SSO logic that both `routes/*` and `web/*` handlers call
  into; `orchestrator.rs` is the one place that wires the workflow engine's
  pure `Outcome` to real database writes, approver resolution, and queued
  tickets; `dispatch.rs` is the background worker that delivers them.
  `directory/` syncs people from Entra ID: `graph.rs` reads Microsoft Graph,
  `plan.rs` works out the changes without making any, and `mod.rs` applies
  them and grants roles at sign-in. `workflow_ops.rs` holds drafts and
  publishing, `ticket_preview.rs` renders tickets (real, previewed and
  test), `connector_registry.rs` and `connections.rs` hold the connections,
  and `catalog_access.rs` decides who sees a service. `retention.rs`
  clears old requests, and `metrics.rs` counts what `/metrics` reports. `web/` is the server-rendered web UI (Askama templates under
  `templates/`) mounted at the site root alongside `/api` -- see
  "The web UI" in FEATURES.md for the page list and `web/session.rs` for how it
  turns the JSON API's bearer-JWT auth into a browser session cookie.

## Data model

All tables live in `migrations/`, applied in order by `sqlx migrate`:

| Migration | Tables | Notes |
| --- | --- | --- |
| `0001_departments.sql` | `departments` | self-referencing `parent_department_id` for a department hierarchy |
| `0002_users.sql` | `users`, `sessions` | a user is local (`password_hash`), SSO (`external_idp_subject`), or both; `sessions` stores only a SHA-256 hash of each refresh token |
| `0003_workflow_definitions.sql` | `workflow_definitions`, `service_catalog_items` | `definition_json`/`field_mapping_json` are the actual workflow graph and per-target-system field mapping |
| `0004_workflow_instances.sql` | `workflow_instances`, `pending_approvals`, `tickets` | one row per in-flight or completed request, its approval(s), and its dispatched ticket |
| `0005_audit_log.sql` | `audit_log` | append-only; never updated or deleted by the application |
| `0006_org_settings.sql` | `org_settings` | singleton (`id = 1`), org display name, seal, `allow_local_signup` |
| `0007_department_logo.sql` | (alters `departments`) | adds `logo_url`, an optional per-department seal override |
| `0008`-`0010` | `password_resets`; (alters `org_settings`, `service_catalog_items`) | password reset tokens, display timezone, catalog slugs/details/targets |
| `0011_service_kind` | (alters `service_catalog_items`) | `kind` (`request`/`troubleshooting`/`urgent`) and `seed_revision` |
| `0012_self_help_checklists` | `service_checklist`, `service_checklist_item`, `service_checklist_bypass`, `checklist_event`, `checklist_draft`; (alters `workflow_instances`) | the self-help gate, its event log, saved progress, and `self_help_json` (the accepted attestation snapshot) |
| `0013_intake_uploads` | `intake_uploads` | requester-attached files for `file` fields |
| `0014_multi_role_users` | `roles`, `user_roles`; (drops `users.role`) | many-to-many roles; each user keeps their old role (the down migration keeps the most privileged one) |
| `0015_department_heads_and_routing` | `approver_groups`, `approver_group_members`; (alters `departments`, `org_settings`) | department head/delegate, approver groups, fallback/escalation/reminder settings |
| `0016_approval_chains` | `service_approval_steps`, `instance_approval_steps`; (alters `pending_approvals`, `workflow_instances`) | per-service approval chains, each request's snapshot, `superseded` approvals, child requests |
| `0017_ticket_outbox` | (alters `tickets`, `workflow_instances`) | the `submitting` status, and each ticket's attempts, next attempt, and whether one may have got through |
| `0018_audit_search` | (alters `audit_log`) | sub-second timestamps, and an index for filtering by action |
| `0019_login_limits` | `login_limits` | recent failed sign-in counts, under hashed keys |
| `0020_session_rotation` | (alters `sessions`) | when a refresh token was exchanged, for its short grace period |
| `0021_sso_only` | (alters `org_settings`, `users`) | requiring single sign-on, emergency accounts, and which account still has its setup password |
| `0022_audit_chain` | `audit_chain`; (alters `audit_log`) | each entry's number and keyed hash; `audit_chain` is one row naming the latest, locked while adding one |
| `0023_request_lifecycle` | `request_events`, `notification_opt_outs`; (alters `workflow_instances`, `tickets`) | statuses that follow the ticket, when each was submitted, questions on hold, and each request's timeline |
| `0024_directory_sync` | `directory_role_mappings`, `directory_department_mappings`, `directory_sync_runs`; (alters `users`, `user_roles`, `org_settings`) | what Entra ID groups and departments mean here, which roles came from there, and what each sync did |
| `0025_authoring` | `connectors`, `catalog_item_audience`; (alters `workflow_definitions`, `tickets`, `service_catalog_items`) | workflow drafts and versions (a workflow's name ties its versions together), encrypted connections, and who sees a service |
| `0026_shared_state` | `sso_pending`, `directory_preview` | what used to be in memory, so that several copies of the app can share it |
| `0027_retention` | `retention_rules`; (alters `workflow_instances`) | how long to keep requests, which have been cleared, and which are on hold |

`0011` onward are reversible (`.up.sql`/`.down.sql`, so `scripts/migrate.sh
revert` works); `0001`-`0010` predate that and are one-way.

`Id = uuid::Uuid` and `Timestamp = chrono::DateTime<Utc>` (see
`crates/model/src/lib.rs`) everywhere. IDs are stored as `BINARY(16)`, not a
string, to keep indexes small.

## Request lifecycle: submitting a service request

1. `POST /api/instances` starts a `WorkflowInstance` against a published
   `WorkflowDefinition`, at that definition's entry step. For a
   `troubleshooting` item with an active checklist, `server::self_help`
   first checks the request's attestation (422 if missing, stale, or
   incomplete) and its snapshot is stored as `self_help_json`.
2. `POST /api/instances/{id}/answers` hands one answer (a `Question`) or a
   set of answers (a `Group`) to `workflow-engine::submit_answer` /
   `submit_group`, which validate them against the current step's fields
   (`workflow-engine::validate`) and return the next `Outcome`.
3. `server::orchestrator` acts on that `Outcome`:
   - `AwaitingAnswer`: just persists the new `current_step_id` and merged
     `answers_json`.
   - `AwaitingApproval`: calls into `approvals::create_for_instance`, which
     resolves the approver, writes `pending_approvals`, and notifies.
   - `ReadyToSubmitTicket`: first asks `server::approval_chain::gate`;
     a service with an approval chain snapshots it (resolving every step
     up front, falling back to the fallback group, 409 otherwise) and the
     request waits as `awaiting_approval` until every step passes. Each
     active step gets one `pending_approvals` row per eligible approver
     (siblings become `superseded` once one decides). Then child requests
     are opened (`server::child_requests`), and it renders the definition's `field_mapping`
     templates against the collected answers, appends the labelled
     answers / fulfillment tasks / self-help attestation
     (`server::ticket_text`, `connectors::ticket_body`) to the target's
     body field, and writes it to `tickets` in the same transaction that
     moves the request to `submitting`. `server::dispatch` takes it from
     there (below).
   - `Finished`: marks the instance `completed`/`rejected`/`cancelled` and
     sets `completed_at`. One whose ticket can be followed becomes
     `submitted` instead of `completed` (see "Following tickets" below).
4. An approval decision (`POST /api/approvals/{id}/decide`) or an expired
   approval (the background poller in `approvals::spawn_expiry_poller`)
   re-enters the same `workflow-engine::advance` path with a synthetic
   answer, so approval handling and question-answering share one code path
   rather than being a special case.

### Ticket delivery

`tickets` is an outbox, drained by the worker in `server::dispatch` (woken
when a ticket is queued, and polling every 15 seconds for retries).

- **Claiming** counts the attempt, sets `maybe_delivered`, and pushes
  `next_attempt_at` out as a 3-minute lease, in one conditional `UPDATE`.
  Two workers can't take the same ticket, and a crash mid-send just makes
  it due again.
- **Before re-sending** a `maybe_delivered` ticket, the worker asks
  `TicketConnector::find_existing` for its `servcat-<ticket id>` reference.
  If that check can't be answered, it doesn't send.
- **On success** the request resumes past its `SubmitTicket` step. On a
  permanent refusal, or after about a day, ticket and request become
  `failed` and admins are emailed once per pass.
- **`dispatch::recover`** runs every 5 minutes for requests a crash left
  between steps: delivered but still `submitting`, or fully approved with
  no ticket queued.

### Following tickets

- **`server::status_sync`** asks each target about its tickets when
  `tickets.next_status_check_at` comes due, and `tickets::apply_state` moves
  the request and writes to its timeline in one transaction. A target that
  doesn't answer ends its pass; the rest of its tickets stay due.
- **`routes::hooks`** only sets `next_status_check_at` to now for Jira and
  Freshservice, so a lost, late, repeated or forged webhook can't put a
  request in the wrong state. If one arrives during a check, that check
  can't overwrite it. The generic webhook target can't be asked, so its
  signed report is applied directly, unless it's older than the last one.
- **`request_events`** is the timeline and two outboxes.
  `server::request_mail` sends emails for rows with `email_pending`, marking
  each first, so a hung mail server can't cause repeats.
  `server::ticket_comments` (part of the dispatch pass) adds rows with
  `push_status = 'pending'` to the ticket. A comment can't be looked up
  first, so one that may have got through is tried at most three times.
- **Withdrawing** locks the ticket and then the request, as dispatch does.
  It's refused while the ticket is `maybe_delivered`.

## Authentication architecture

Both paths end at the same place: `auth::issue_token_pair`, which mints a
short-lived JWT access token and an opaque refresh token, rotated on
use with a 60 second grace period (stored only as a SHA-256 hash in
`sessions`).

```
Local:  POST /api/auth/login  ---------------------------> token pair

SSO:    GET /api/auth/sso/login
          -> redirect to Entra ID (PKCE + nonce recorded in sso_pending)
        GET /api/auth/sso/callback  (Entra ID redirects back with ?code&state)
          -> exchange code for an ID token, validate it (JWKS signature,
             issuer, audience, nonce)
          -> match/create the local User row
          -> redirect to SSO_FRONTEND_REDIRECT_URL?code=<one-time code>
        POST /api/auth/sso/token  { code }  ---------------> token pair
```

`crates/server/src/sso.rs` implements the OAuth2 authorization-code + PKCE
flow and ID token validation directly against `reqwest` and `jsonwebtoken`
rather than pulling in a dedicated OAuth/OIDC crate, to keep the dependency
footprint small and keep full control over what gets validated (issuer,
audience, nonce, signature) and how identities get matched to local users.

Sign-ins in progress and one-time codes are rows in `sso_pending` that
expire, stored by the hash of their code, so any copy of the app can finish
what another began.

User matching on a successful SSO login, in order:

1. `external_idp_subject` matches an existing user: that's them.
2. No subject match, but the asserted email matches an existing user with
   no `external_idp_subject` yet: link it (this is how an admin
   pre-provisions an approver/admin account by email ahead of that
   person's first SSO login).
3. Neither matches: auto-provision a new `requester`. This is safe because
   Entra ID (via app assignment or conditional access on the tenant) is
   what actually gates who can complete a login at all, a materially
   different trust boundary than local self-registration, which is why the
   two aren't governed by the same toggle.

Then, for a new or newly linked user with directory sync on, their
department and manager are looked up in Microsoft Graph (8 seconds at most;
a failure leaves it to the next sync), and roles are granted or revoked from
the token's `groups` and `roles`. `user_roles.from_directory` marks those
grants, so hand-given roles are never revoked this way.

## Uploads

Org/department seal uploads (`crates/server/src/uploads.rs`) take the
image as a raw request body with `Content-Type` set accordingly (not
`multipart/form-data`), validate it against an allowlist (PNG, JPEG, SVG,
WebP) and a 5MB cap, and write it under `UPLOADS_DIR` with a random
filename per upload (so a replacement doesn't collide with a cached copy
of the old file at the same URL). `routes/uploads.rs` serves them back with
a small hand-rolled handler rather than `tower_http::services::ServeDir`,
since this only ever needs to serve the fixed, small set of image files
this server itself wrote.

Requester attachments for `file` fields (`crates/server/src/intake_files.rs`)
are different: they're personal data (e.g. an ID photo), written under
`UPLOADS_DIR/intake/<instance id>/`, typed by sniffing their bytes rather
than trusting `Content-Type`, recorded in `intake_uploads`, and served only
through authenticated routes to the requester and agents/admins. The public
`/uploads` route refuses the `intake/` prefix. An answer references an
upload by id, and the server fills in its filename/type/size from its own
row, so a client can't claim another request's file.

## Deployment topology (Docker)

```
                        +-------------------+
   :80/:443 (optional)  |  caddy             |
   ------------------->  |  (profile: caddy)  |
                        +---------+----------+
                                  |
                                  v
                        +-------------------+        +-------------------+
   host:APP_PORT ------> |  app               | -----> |  mariadb           |
   (default 8080)       |  servcat-server    |        |  servcat-db        |
                        +-------------------+        +-------------------+
                          servcat_uploads volume        servcat_db_data volume
                                                         127.0.0.1:DB_PORT published
                                                         (default 3306, host
                                                         tooling only)
```

- `mariadb`'s port is published to `127.0.0.1` only, so `scripts/migrate.sh`
  (sqlx-cli, run on the host) and `scripts/backup-db.sh` can reach it
  without exposing the database to the network.
- `app`'s healthcheck hits `GET /health/ready`; `mariadb`'s healthcheck requires
  `--innodb_initialized`, with a 120-second `start_period` because a brand
  new data volume's first-time initialization can take well over a minute,
  longer than the default retry budget would tolerate.
- Re-running `docker compose up -d --build` after a code change only
  rebuilds and recreates `app`; `mariadb` (and its data) are untouched,
  which is what gives a redeploy its low downtime.
- **More than one copy of `app`** can run against one database. They need the
  same `.env` secrets and the same uploads folder (a shared volume). Work
  that must happen once is claimed in the database, or done under a named
  lock (`db::lock`). Connection changes reach other copies within 30 seconds.
  Each copy has its own `/metrics` request counts and its own audit check.
- `caddy` only runs under the `caddy` Compose profile (`install.sh` sets
  `COMPOSE_PROFILES=caddy` in `.env` if you ask it to manage TLS for you).

## Design decisions worth knowing about

- **Bearer JWTs, not cookies.** The API is consumed by both a browser SPA
  and a Tauri desktop app (a different origin/custom scheme), where a
  cookie-based session doesn't travel cleanly. A refresh token is opaque
  and replaced on use specifically so a leaked value soon stops working and a
  logout/deactivation can revoke it immediately, unlike a stateless JWT
  that's only bounded by its (short) TTL.
- **`org_settings` is a real table, not env vars**, even though `APP_NAME`
  and `ALLOW_LOCAL_SIGNUP` env vars exist. The env vars only seed the row
  once, on first startup against a fresh database; an admin changes them
  afterwards through the API without a redeploy.
- **Workflow definitions and field mappings are JSON in the database, not
  Rust types matching each catalog item.** Reconfiguring what a catalog
  item asks, or which Jira project/GLPI entity type it targets, is an
  admin action, not a code change.
