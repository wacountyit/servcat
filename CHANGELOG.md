# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.1.2] - 2026-12-22

### Fixed

- A workflow that sends to a webhook and has no ticket fields of its own
  could be published and tested, but every request then failed. It now sends
  the answers, as the preview shows.
- In the workflow builder, typing in one box and clicking straight into
  another lost the click.
- Self-help steps ticked just before leaving the page weren't always saved.
- Red and green text in dark mode was too dark to read easily, and the
  workflow builder's icon buttons had no names for screen readers.
- `backup-db.sh`, `restore-db.sh` and `migrate.sh` weren't executable. A
  backup that failed halfway is no longer kept, and restoring an older backup
  no longer leaves newer tables behind to break the next start.
- The workflow builder dropped the fulfillment queue of a question's
  options, and turned a department head approver into a requester.
- Freshservice's numeric fields (`priority`, `status`, ...) are now sent as
  numbers. A field mapping could only send them as text.
- **Docker installs couldn't send tickets.** `docker-compose.yml` never
  passed the Jira, GLPI, Freshservice or webhook settings from `.env` to the
  app, nor `SEED_DEMO_DATA`. **Run `docker compose up -d` to pick them up.**
- A wrong password, a finished password reset and a failed Microsoft sign-in
  each led to a "Failed to deserialize query string" error page instead of
  the sign-in form and its message.
- Opening several pages at once after 15 idle minutes could send some of
  them to the login page. A refresh token now keeps working for 60 seconds
  after it's exchanged; signing out, resetting the password or deactivating
  the account still ends it immediately. Migration 0020 (reversible).

### Changed

- **`scripts/backup-db.sh` now also backs up uploaded files**, and
  `restore-db.sh` puts them back. Both find ServCat from where they are, so
  if you edited `PROJECT_DIR` in them, undo that (`git checkout scripts/`)
  before you pull. Other settings are in `scripts/backup-lib.sh`.
- Docker's health check now also needs the database to be reachable.
- **Publishing a workflow now moves the services that use it** to that
  version, and only one version is offered at a time. Requests already
  started finish on the version they began with.
- A workflow is checked before it's published: steps that lead nowhere,
  conditions on questions nobody is asked, and ticket fields that can't be
  filled in are refused. One that a service uses can't be unpublished (API:
  409), and new services need a published workflow (API: 400).
- **Requests follow their tickets.** A request sent to Jira, GLPI or
  Freshservice is no longer "Completed" on delivery, but "With IT", then
  whatever IT does with it. API clients: `submitted`, `in_progress_it`,
  `resolved` and `closed` are new statuses. Existing requests stay
  `completed`. The Jira, GLPI and Freshservice accounts need permission to
  read tickets and comment on them.
- **Requesters now get emails** when a request is received, approved, with
  IT, and resolved. Each person can turn them off under "Email settings".
- **Tickets are delivered in the background.** Submitting or approving no
  longer waits on the ticketing system. If it's down, tickets are retried
  for about a day; before any retry that might duplicate a ticket, ServCat
  searches for the one it may already have created. API clients: the last
  answer or approval now returns `submitting`, not `completed`.
- Tickets carry a `servcat-<id>` reference (Jira label, Freshservice tag,
  last line of a GLPI description, webhook `Idempotency-Key` header). The
  Jira account needs permission to search the project, and the GLPI user to
  search tickets.
- A ticket that can't be prepared (broken mapping, no connector) no longer
  shows an error to whoever clicked; it goes to the Dispatch page.
- "General Information / Question" in the starter catalog now creates a
  ticket; before, nobody in IT was shown those questions. **Existing
  installs: click "Load starter catalog" on `/admin/catalog` once.** An item
  you pointed at your own workflow is left alone.
- "Load starter catalog" no longer puts back an approval chain an admin
  removed.
- Changing a service's kind is audited as `catalog.update`, no longer
  `catalog.kind.update`.
- API: deactivating a service, or publishing a workflow, that doesn't exist
  now returns 404 instead of succeeding.
- README split up: features are in FEATURES.md, the API in docs/API.md.

### Added

- **Retention** (`/admin/retention`): clear answers, files and comments from
  requests a set time after they close, by kind of request, with holds for
  ones you must keep. Off until you set it.
- Nightly backups and a weekly test that they can be restored, as systemd
  timers. See "Backups" in SECURITY.md.
- `GET /health/ready`, Prometheus metrics at `GET /metrics` (set
  `METRICS_TOKEN`), and JSON logs (`LOG_FORMAT=json`).
- More than one copy of the app can run against the same database.
- Releases and Docker images are signed, list what's in them (SBOM), and are
  only published once the server's tests pass, including the database ones.
- Browser tests of the main paths, and accessibility checks of every main
  page.
- Migrations 0026 and 0027 (reversible, but going back loses retention rules
  and holds).
- **Workflows can be edited** (`/admin/workflows`). Changes are made in a
  draft, compared with the version in use, then published. Go back to an
  earlier version, copy a workflow, or archive it.
- **A ticket field editor**, with each system's usual fields, a live preview
  from sample answers, and a test ticket.
- **Connections to ticketing systems can be set up in ServCat**
  (`/admin/connections`), several per system, each tested when saved and
  every 15 minutes. Credentials are stored encrypted; the settings in `.env`
  keep working and stay the default. They can only reach public https
  addresses: **if your ticketing system is on your own network, list its
  host in `CONNECTOR_ALLOWED_HOSTS` first.** `CONNECTOR_KEY` is optional.
- Services can be shown only to some departments or roles.
- Nested "all of", "any of" and "not" conditions in the workflow builder.
- Migration 0025 (reversible, but going back loses connections and who
  services are limited to).
- **Departments, managers and leavers from Entra ID** (`/admin/directory`).
  See what would change, apply it, and ServCat keeps itself up to date every
  6 hours, deactivating people disabled or deleted there. Off until you turn
  it on. **The app registration needs the Microsoft Graph application
  permission `User.Read.All`, with admin consent.**
- Roles from Entra ID groups or app roles, applied at each Microsoft
  sign-in. Roles given by hand aren't affected.
- `/admin/routing` lists what needs fixing in Entra ID while the sync is on,
  and open requests whose approvers have all been deactivated.
- `AZURE_LOGIN_URL` and `MICROSOFT_GRAPH_URL` for government clouds.
- Migration 0024 (reversible).
- A timeline on every request, with IT's own status and when it last changed.
  Optional webhooks from Jira and Freshservice make changes show up in
  seconds, and a webhook receiver can report status (`POST /api/hooks/...`).
- Withdrawing a request, before or after it reaches IT.
- Comments between requester, approvers and staff, copied to the ticket.
- Approvers can ask for more information, which holds the approval until the
  requester answers.
- "All Requests" for agents and admins, with search and filters, including
  requests that have gone quiet. "My requests" shows service names, search
  and pages; approvals come in pages too.
- Migration 0023 (reversible, but going back loses comments and timelines).
- "Require Microsoft sign-in" setting: passwords then only work for accounts
  marked as emergency accounts. Migration 0021 (reversible).
- Admin pages show a reminder while the account ServCat was installed with
  still has its original password.
- The audit log detects entries changed, removed or added directly in the
  database, with a daily check and one on demand. Migration 0022
  (reversible). **If you replace `JWT_SIGNING_SECRET`, set `AUDIT_LOG_KEY` to
  the old value.** The CSV export has two new columns at the end.
- `/admin/dispatch`: failed and waiting tickets, why they failed, and
  re-sending them, optionally with a corrected target or field mapping
  that can be saved to the workflow. Re-sends and corrections are audited.
- The audit log now records service, workflow, department and settings
  changes (with before and after values), approval decisions, sign-ins and
  failed sign-ins with their address, password resets, and ticket outcomes.
- Audit log filters, on the page and `GET /api/audit-log`, and CSV export.
- Migration 0018 (reversible): sub-second audit timestamps and an index.
- Admins are emailed when tickets are given up on.
- Requests cut off by a crash or restart between approval and ticket are
  picked back up automatically.
- Migration 0017 (reversible). Tickets an older version left stuck as
  `pending` become `failed` and are listed for review; they are not re-sent
  automatically.

### Security

- Updated dependencies with known vulnerabilities, among them the email, TLS
  and JSON libraries. They are now checked weekly.
- Password sign-ins are limited: repeated failures block further attempts
  for 1 to 15 minutes, per account and per address. API clients get `429`
  with `Retry-After`. Migration 0019 (reversible). **Behind your own reverse
  proxy, make sure it sends `X-Forwarded-For`**, or everyone shares one
  address's limit.
- Ticket connectors and the Entra ID client now have connect and request
  timeouts. An unresponsive ticketing system used to leave an approved
  request stuck with its ticket `pending`; it is now recorded as failed.
- Fixed an open redirect after login: `next=/\host` was accepted as a
  same-site path. `next` is also encoded when a failed login carries it over.
- Session cookies are marked `Secure` when `APP_BASE_URL` is https
  (`COOKIE_SECURE` overrides). **If you set an https `APP_BASE_URL` but sign
  in over plain HTTP, set `COOKIE_SECURE=false` or sign-in will fail.**
- Added a Content-Security-Policy and other security headers to every
  response; uploaded seals are served sandboxed so script in an SVG can't run.

## [0.1.1] - 2026-10-01

### Added

- Multi-role users (`user_roles`, new `department_head` role): permissions
  are the union of a user's roles; admin UI checkboxes; audited grants and
  revokes; last-admin and sitting-head guards.
- Department heads and delegates, approver groups, and per-service approval
  chains that gate ticket dispatch, with the approval trail on the request
  page and in every ticket body, required rejection reasons, requester
  rejection emails, reminders with delegate escalation, a "My approvals"
  inbox with filters and a nav count, and head self-requests escalating
  instead of self-approving. Seeded device/equipment services get a
  department-head step; New Employee equipment opens linked child requests.
- Specific approval-routing errors (instead of one generic 409), an
  optional fallback approver group, and `/admin/routing` to find and bulk
  fix users with incomplete routing.
- Optional demo data (`SEED_DEMO_DATA`, `DEMO_USER_PASSWORD`).
- Structured intake forms: `Group` workflow steps (several fields on one
  screen) and new field types (`yes_no`, `checkbox`, `checkbox_group`,
  `radio`, `file`), `show_if` follow-up fields, per-field help, file type/
  size limits, and fulfillment queues. Answers are validated server-side
  (422 with per-field errors) and every outbound ticket lists them as
  labelled lines plus "Fulfillment tasks", in each target's body format.
- Self-help gate: catalog item `kind` (`request`/`troubleshooting`/
  `urgent`), DB-backed checklists with bypass reasons, a "Before you submit
  a request" panel that works without JavaScript, server-side attestation
  enforcement (422) shared by the web UI and `POST /api/instances`, the
  attestation in the ticket body, an admin editor at
  `/admin/catalog/{id}/checklist`, and a per-item deflection report.
- Requester file attachments (e.g. a new hire's ID photo), stored outside
  the public uploads path and served only to the requester and staff.
- Freshservice connector (`FRESHSERVICE_BASE_URL`/`FRESHSERVICE_API_KEY`).
- Starter catalog revision 2: a structured New Employee Account Creation
  form modeled on HR's new-hire form, checkbox/radio/date conversions for
  other items, three urgent and nine troubleshooting items with seeded
  checklists, applied to existing installs once and only where untouched.
- Migrations 0011-0013, reversible.
- Database-backed integration tests (`TEST_DATABASE_URL`, see TESTING.md).

### Fixed

- Catalog search/category filtering never worked: `catalog_search.js` was
  never served, and `[hidden]` lost to rules that set `display`, so cards
  couldn't be hidden anyway.

## [0.1.0] - 2026-09-18

### Added

- Workflow engine (`workflow-engine`): a pure graph interpreter over
  admin-authored `WorkflowDefinition`s (`Question`, `Branch`,
  `WaitForApproval`, `SubmitTicket`, `End` steps).
- Ticket connectors (`connectors`): `TicketConnector` trait with Jira,
  GLPI, and generic webhook implementations, plus a Tera-template-based
  field-mapping renderer for translating collected answers into each
  target system's required shape.
- Approvals (`approvals`): approver resolution (`Static`,
  `ManagerOfRequester`, `RoleInDepartment`), a (log-only) notifier, and a
  background poller for expired approvals.
- Core domain and schema: departments (with a parent/child hierarchy),
  users, workflow definitions and catalog items, workflow instances,
  pending approvals, tickets, and an append-only audit log
  (`migrations/0001` through `0005`).
- Axum API (`server`) exposing all of the above, with local email/password
  authentication (Argon2id, short-lived JWT access tokens, single-use
  hashed refresh tokens).
- Microsoft Entra ID (Azure AD) single sign-on: authorization-code + PKCE
  flow, ID token validation against Entra ID's JWKS (signature, issuer,
  audience, nonce), and a one-time handoff-code exchange so Entra ID's
  tokens never reach the browser directly (`crates/server/src/sso.rs`,
  `routes/sso.rs`).
- Local self-registration (`POST /auth/register`), off by default and
  gated by a runtime-editable `org_settings.allow_local_signup` flag
  rather than an env var requiring a redeploy to change
  (`migrations/0006_org_settings.sql`).
- Organization branding: an editable org display name and org-wide seal,
  plus an optional per-department seal override
  (`migrations/0007_department_logo.sql`), served through a public
  `GET /config` endpoint for a not-yet-authenticated frontend to read.
- Docker deployment: a multi-stage `Dockerfile` for this multi-crate
  workspace, a `docker-compose.yml` (MariaDB, the app, and an optional
  Caddy reverse proxy behind a Compose profile), and `install.sh`, an
  interactive installer that generates secrets, prompts for the host
  port/reverse-proxy/CORS/bootstrap-admin/SSO settings, and brings the
  stack up.
- Operational scripts: `scripts/migrate.sh` (sqlx-cli wrapper),
  `scripts/backup-db.sh`, and `scripts/restore-db.sh`.
- Project documentation: this file, plus `ARCHITECTURE.md`, `SECURITY.md`,
  `TESTING.md`, and `CONTRIBUTING.md`.
- CI/CD (`.github/workflows/`): `ci.yml` (`cargo fmt`/`check`/`clippy -D
  warnings`/`test`, plus a Docker build smoke test, on every PR and push to
  `main`), `docker-publish.yml` (builds and pushes to GHCR on `main` and
  version tags, no secrets to configure), and `release.yml` (a version tag
  builds a standalone release binary and cuts a GitHub Release).
- `Mailer` (`crates/approvals`), a shared SMTP relay client
  (`SMTP_HOST`/`SMTP_PORT`/`SMTP_SECURITY`/`SMTP_USERNAME`/`SMTP_PASSWORD`/
  `SMTP_FROM_ADDRESS`/`SMTP_FROM_NAME`, plus `APP_BASE_URL` for links back
  to this deployment), backing two features:
  - `SmtpNotifier`: emails an approver when a `PendingApproval` is created
    for them, with a link straight to `/approvals`. Falls back to the
    existing log-only `LoggingNotifier` when SMTP isn't configured, same
    as before.
  - Self-service password reset: `POST /auth/password-reset/request`/
    `.../confirm` (and the web UI's `/forgot-password` ->
    `/reset-password` pages), backed by single-use, 30-minute tokens
    (`password_resets`, migration `0008`) hashed the same way as
    `sessions.refresh_token_hash`. Unavailable entirely (404 from the
    API, hidden/redirected in the web UI) unless SMTP is configured.
- `org_settings.timezone` (migration `0009`), an admin-only setting
  (`/admin/settings`, `PATCH /admin/settings`) controlling how timestamps
  are *displayed* in the web UI and approval notification emails --
  stored/transmitted timestamps remain UTC everywhere regardless.
  Defaults to `UTC`; rejects anything that isn't a recognized IANA
  timezone name.
- `install.sh` now interactively prompts for SMTP (host, port, security
  mode, optional credentials, from-address/name), mirroring the existing
  Entra ID SSO prompt -- optional, blank host skips it (writing blank
  `SMTP_*` vars so a re-run doesn't re-prompt), same as before this was
  only configurable by hand-editing `.env` after install.
- Admin-only audit log viewer: `GET /api/audit-log` (paginated,
  `?page=`/`?page_size=`) and `/admin/audit-log` in the web UI, resolving
  `actor_user_id` to a display name and rendering timestamps through the
  new `org_settings.timezone` setting. `audit_log` itself was already
  populated (user create/update/deactivate) but had no way to read it
  back short of querying the database directly.
- Visual drag-and-drop workflow graph builder for `/admin/workflows`'s
  "Create a workflow definition" form (`crates/server/static/
  workflow_builder.js`), replacing the hand-typed JSON textarea as the
  primary way to author a `WorkflowGraph`. Add/wire/drag
  `Question`/`Branch`/`WaitForApproval`/`SubmitTicket`/`End` step nodes;
  the builder serializes to the exact same `graph_json` the form always
  posted, so no server-side change was needed for the create path itself.
  An "Advanced: edit as JSON" section stays live-synced with the builder
  for cases it doesn't cover visually (nested AND/OR/NOT conditions are
  round-tripped losslessly but not buildable from scratch in the UI), and
  a validation error now re-populates the builder with what was actually
  submitted instead of discarding it.

### Fixed

- The workflow graph builder's step cards were absolutely positioned on a
  fixed-height canvas, so they could overflow their container and overlap
  the "Advanced: edit as JSON" section and the submit button, and its
  connector lines were bezier curves drawn across arbitrary, unbounded
  distances -- a shape that renders as a large filled blob if `fill: none`
  ever fails to apply for any reason (a CSS class not matching, a stylesheet
  load race, etc.), rather than degrading harmlessly. Replaced the canvas
  with an ordinary vertical list of collapsible, reorderable step cards in
  normal document flow (so the container always sizes to its content by
  construction) connected by tiny, fixed-size straight-line connectors
  (geometrically incapable of enclosing a visible area even if unstyled).
  Also added: move up/down per step, a live (not just at-submit) validation
  status covering entry point / dangling references / duplicate ids / at
  least one End step, and consistent label-above-control spacing throughout
  the builder's fields.
- The top nav's contents spanned the full viewport width while page content
  was capped at a much narrower 960px, so on a wide/high-resolution display
  the nav and the page looked visually disconnected. Both now share a
  1160px max-width container, and the base font size is 16px (was 15px).
- The admin sub-nav (Users/Departments/Catalog/Workflows/Settings/Audit
  log) was plain underlined links with no strong active-state affordance;
  restyled as folder-style tabs matching the top nav's visual language.
- Catalog/My Requests/Approvals empty states were a single centered line of
  text with no consistent container; now a bordered, padded panel, with a
  "Manage catalog items" button for admins on an empty Catalog and a
  "Browse the catalog" button on an empty My Requests.
- No focus-visible styling was defined for any interactive element (links,
  buttons, form controls), relying entirely on inconsistent browser
  defaults that are easy to lose against this app's custom-styled
  buttons/inputs. Added a uniform `:focus-visible` outline + ring.
- The workflow definitions table showed only a header row with no
  workflows yet, with no indication that this was expected. Added an
  explicit "No workflows yet" row.
- The requester-facing `/requests/{id}` page never surfaced the resulting
  ticket once a `SubmitTicket` step dispatched successfully (or failed),
  even though `tickets.external_ticket_id`/`external_ticket_url` were
  already captured in the database. It now shows a link to the external
  ticket when the connector returns a URL, the bare reference otherwise,
  and a plain "contact IT support" message (with the raw connector error
  visible to admins/agents only) on dispatch failure.
- `install.sh` computed `public_base_url` for the reverse-proxy/HTTPS setup
  step but never wrote it to `.env` as `APP_BASE_URL`, so a fresh install
  would silently ship with broken/relative links in approval-notification
  and password-reset emails until an admin noticed and added it by hand.
  Now written automatically whenever the installer resolved a real
  address (skipped, with an explanation, for the bare-IP Caddy branch,
  which only has a `<this-host-ip>` placeholder at that point).
- README.md/SECURITY.md described `audit_log` as covering "catalog/
  workflow changes ... approval decisions" alongside user/role changes;
  only the latter was ever actually recorded. Corrected to describe what's
  actually wired up today, and noted in "Known gaps."
- MariaDB's host-side port was hardcoded to `3306` in `docker-compose.yml`
  with no way to change it, so `docker compose up` would fail outright
  (`port is already allocated`) on a host already running some other
  MySQL/MariaDB instance -- the same class of problem `APP_PORT` already
  solved for the app's own port. `install.sh` now checks 3306 the same
  way it already checks 8080 and prompts for an alternate `DB_PORT` if
  it's taken; `docker-compose.yml`'s port mapping reads `DB_PORT` (default
  3306). Since `DATABASE_URL` (used by `scripts/migrate.sh` on the host)
  embeds this port directly, port selection now happens *before* `.env`
  is generated instead of after, and re-running `install.sh` against an
  older `.env` that predates `DB_PORT` backfills it and fixes up
  `DATABASE_URL`'s port to match.
- `docker-compose.yml`'s `app` service never actually passed
  `SMTP_*`/`APP_BASE_URL` through to the container's environment, even
  though `.env` (and now `install.sh`'s SMTP prompt) had them -- approval
  notifications and password reset would silently stay disabled under
  `docker compose up` regardless of `.env` being configured correctly.
- Documented concrete rate-limiting options (nginx `limit_req` snippet,
  the bundled Caddy's lack of built-in rate limiting, and the option of
  just not exposing this publicly) in SECURITY.md's production hardening
  checklist, in place of a bare "put a rate limit in front of it" note.
- `docker-compose.yml`'s MariaDB healthcheck lacked a startup grace
  period, so a brand-new data volume's first-time initialization (which
  can take well over a minute) could get marked unhealthy before it ever
  finished, blocking the `app` container from starting. Added a
  120-second `start_period`.
- `.gitignore`'s original backup-artifact pattern (`*.sql`) would have
  also ignored `migrations/*.sql`, which is tracked source, not backup
  output. Scoped to the actual compressed formats `scripts/backup-db.sh`
  produces (`*.sql.gz`, `*.sql.xz`, `*.dump`) with an explicit
  `!/migrations/*.sql` safety net.
- `Cargo.toml` declared `license = "MIT"` while the repository's actual
  `LICENSE` file was AGPL-3.0. Corrected `Cargo.toml` to match the license
  that's actually in effect (`AGPL-3.0-or-later`).

### Changed

- The host-side Docker port is now configurable (`APP_PORT` in `.env`,
  prompted by `install.sh` with automatic detection of whether 8080 is
  already taken) instead of hardcoded, since the app container always
  listens on 8080 internally regardless of the host mapping.
- Ran `cargo fmt --all` across the whole workspace (44 files, whitespace
  and import-ordering only, no behavior change; verified by an identical
  `cargo check`/`test`/`clippy` result before and after) so `ci.yml`'s
  `cargo fmt --all -- --check` job could become a required gate instead of
  an advisory one.

[Unreleased]: https://github.com/wacountyit/servcat/compare/v0.1.2...HEAD
[0.1.2]: https://github.com/wacountyit/servcat/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/wacountyit/servcat/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/wacountyit/servcat/releases/tag/v0.1.0
