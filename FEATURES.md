# Features

What ServCat does, how each part behaves, and what it doesn't do yet. For
installing it, see [README.md](README.md); for how it's built,
[ARCHITECTURE.md](ARCHITECTURE.md).

- [The web UI](#the-web-ui)
- [Structured intake forms](#structured-intake-forms)
- [Self-help checklists](#self-help-checklists)
- [Roles, departments, and approval chains](#roles-departments-and-approval-chains)
- [Ticket dispatch](#ticket-dispatch)
- [After it's submitted](#after-its-submitted)
- [Audit log](#audit-log)
- [Retention](#retention)
- [Monitoring](#monitoring)
- [Signing in](#signing-in)
- [Organization branding](#organization-branding)
- [Known limitations](#known-limitations)

## The web UI

The web UI is server-rendered with [Askama](https://docs.rs/askama)
(compile-time-checked HTML templates, `crates/server/templates/`) and lives
in `crates/server/src/web/`, mounted at the site root alongside the JSON API
(nested under `/api`, see [docs/API.md](docs/API.md)). It authenticates browsers
via an httponly session cookie bridged to the same JWT/refresh-token
machinery the JSON API uses (`crates/server/src/web/session.rs`) rather than
a bearer header, so there's no separate frontend deployment, build step, or
Node toolchain -- `cargo build` produces one binary that serves both.

Pages, by role:

- **Everyone**: `/` dashboard, `/catalog` (browse + start a request; a
  `troubleshooting` item shows a "Before you submit a request" self-help
  checklist first, and its Request button stays disabled until every
  required step is checked or a bypass reason is picked -- works without
  JavaScript, see "Self-help checklists" below),
  `/requests` and `/requests/{id}` (the request wizard -- each `Question`
  step renders as one form and each `Group` step as one screen of related
  fields, matching how `workflow-engine` actually advances an instance),
  `/approvals` (decide anything resolved to you, regardless of role --
  same as the JSON API), `/account/notifications` (which emails you get).
- **Agent and admin**: `/staff/requests`, every request, with filters.
- **Admin** (`/admin/users`, `/admin/departments`, `/admin/directory`,
  `/admin/routing`, `/admin/catalog`,
  `/admin/workflows`, `/admin/connections`, `/admin/dispatch`, `/admin/settings`,
  `/admin/audit-log`): user/
  department/catalog management, org branding/signup toggle, workflow
  definitions, and the audit log.
  `/admin/catalog/{id}/checklist` sets an item's kind, edits its self-help
  checklist and bypass options, and shows its deflection report.
  `/admin/workflows` and `/admin/connections` are described under
  "Workflows" and "Connections" below.

## Structured intake forms

A workflow step is either a single `Question` or a `Group` of fields shown
on one screen. Field types: `text`, `text_area`, `number`, `date`,
`yes_no`, `checkbox`, `checkbox_group`, `select`, `radio`, `file` (plus the
older `boolean`/`multi_select`). A field can have `help_text`, a `show_if:
{field, equals}` condition (follow-ups appear only when relevant, toggled
live by `static/intake_form.js` and shown with a hint without JS), `file`
limits (`accept`, `max_bytes`, 10MB ceiling; the type is sniffed from the
bytes), and a fulfillment `queue` (on the field or on an option). All
validation runs server-side in `workflow-engine::validate`. Outbound
tickets list every answer as a labelled line ("Desk phone: Yes"), the
queued items under "Fulfillment tasks", and the requester's self-help
attestation -- appended to Jira's `description` (as an Atlassian
Document), GLPI's `content` / Freshservice's `description` (HTML), or a
webhook's `description` (text, plus a structured `servcat` copy). A field
mapping can place this text itself with `{{ ticket_body }}`,
`{{ answers_text }}` or `{{ self_help_text }}`, in which case it isn't
appended again.

## Self-help checklists

A catalog item's `kind` is `request` (normal), `troubleshooting` (gated by
its checklist), or `urgent` (never gated). A gated request can only be
started with an attestation -- the checklist's current version plus every
required item id, or one of its bypass reason codes -- checked in
`server::self_help` for both the web UI and the API; the UI disabling its
button is a convenience only. Checklist content (items, Markdown "How?"
help, bypass options) lives in the database and every item edit bumps the
version. Views, completions, submissions and bypasses are recorded in
`checklist_event` for the per-item deflection report.

The starter catalog seeds nine troubleshooting items and three urgent ones.
On an existing install, "Load starter catalog" applies these upgrades once
per item, skipping anything an admin has changed (see `catalog_seed`).

## Roles, departments, and approval chains

A user holds any combination of roles (`approver`, `department_head`,
`agent`, `admin`; everyone is implicitly a `requester`), stored in
`user_roles`; permissions are the union, and every check is "has role X"
on the server. Roles are re-read on every request, so a change applies
immediately. The last active admin can't be demoted or deactivated, and
`department_head` can't be revoked from someone who still heads a
department.

Each department has a head (who must hold `department_head`) and an
optional delegate, who covers the head's approvals while delegation is on.
A service's approvals are an ordered chain (`manager`, `department_head`,
`finance`, `security`, `data_owner`, `group:<name>`; edit at
`/admin/catalog/{id}/approvals`), and its ticket is only dispatched once
every step approves; until then the requester sees "Pending approval:
<step>". A rejection needs a reason, ends the request, and emails the
requester. The trail is shown on the request and included in the ticket.
Nobody approves their own request: a head requesting something escalates to
the parent department's head (or the fallback group), and a step whose
approver already approved an earlier step is skipped. Steps pending longer
than the reminder setting get one reminder and, optionally, go to the
delegate. The catalog's approval label is generated from the chain.

When an approver can't be resolved, the request goes to the fallback
approver group (set at `/admin/routing`); without one it's refused with a
409 naming the specific reason (shown to staff; requesters see who to
contact). `/admin/routing` (and `GET /api/admin/routing-issues`) lists
users whose manager, department, or department head is missing, with a bulk
fix, and open requests whose approvers have all been deactivated. With
directory sync on (below), it leads with what to fix in Entra ID. A fresh
install's bootstrap admin has no manager or department, so its
requests need routing set up first -- or start with `SEED_DEMO_DATA=true`.

## Microsoft directory

`/admin/directory` keeps people's details right from Entra ID. It uses the
same app registration as Microsoft sign-in.

**Departments, managers and leavers.** Give the app registration the
Microsoft Graph *application* permission `User.Read.All` with admin consent,
then "Check for changes now" lists what would change. Applying it turns the
sync on; it then runs every 6 hours. If anything changed since you looked,
you're asked to look again.

- Department, manager and job title follow Entra ID. A blank department or
  manager there never erases one set in ServCat.
- Departments match by name. Point the others at a ServCat department, add
  them as new ones, or leave them out.
- A manager without a ServCat account gets one, so approvals reach them.
  Nobody else is added until they sign in; a new hire's first sign-in looks
  up their department and manager straight away.
- People disabled or deleted in Entra ID are deactivated and signed out, and
  reactivated if they're enabled again. Emergency accounts, the last admin,
  and accounts that exist only in ServCat are left alone.
- A sync that would deactivate more than 10% of people (and more than 5)
  changes nothing and emails the admins, until one of them applies it.

**Roles from groups.** Map a group's object ID, or an app role's value, to a
role. It's granted at sign-in and taken away at the first sign-in without it;
roles given by hand stay. For groups, add a groups claim to the app
registration and choose "Groups assigned to the application". Microsoft
leaves the list out for people in more than 200 groups; ServCat then takes
nothing away and says so in the audit log.

Everything it changes is in the audit log.

## Workflows

A workflow is what a service asks, who approves it, and the ticket it sends.

- **Drafts and versions.** Editing makes a draft; publishing it moves every
  service using the workflow to the new version. Requests already started
  finish on the version they began with. Published versions never change, and
  any of them can be put back into use.
- **What changed** since the version in use is listed in words on the draft's
  page. Two people editing the same draft can't overwrite each other.
- **Before publishing**, ServCat checks that every step leads somewhere, that
  conditions only look at questions the workflow asks, and that the ticket's
  fields can be filled in.
- **The builder** covers questions, branches with nested conditions,
  approvals, tickets and ends. The fields of a field group are still edited
  as JSON.
- **Ticket fields** start with the ones the chosen system usually wants.
  Click a value (an answer, the requester's email) to insert it. The preview
  shows the ticket for made-up answers, which you can change, and "Send a
  test ticket" creates a real one, titled "[ServCat test]".

Starter-catalog workflows you edit become yours: "Load starter catalog"
no longer updates them.

## Connections

The ticketing systems tickets go to. Set them in `.env`, or at
`/admin/connections`, where there can be several of each kind, for example a
sandbox project to test against.

- The one in `.env` is the default for its kind; without it, the oldest one
  that's turned on. A workflow can choose a certain one instead.
- "Test" signs in without creating anything. ServCat also does this every 15
  minutes, except for webhooks, where it only sees whether something answers.
- A ticket stays with the connection it was sent through. Turning a
  connection off stops new tickets; existing ones are still followed.
- Credentials are encrypted and never shown again. See
  [SECURITY.md](SECURITY.md) for the key, and for which addresses
  connections may reach.

## Who sees a service

A service can be limited to some departments (including the ones beneath
them) or roles, on its edit page under `/admin/catalog`. To everyone else it
doesn't exist: not in the catalog, not by link, not through the API. Admins
and agents see every service. If all the departments it was for are deleted,
only they do. Requests that a form opens by itself, like a new employee's
phone, aren't limited by this.

## Ticket dispatch

Once a request is answered and approved, its ticket is queued and a
background worker delivers it. Nobody waits on the ticketing system: the
requester sees "Submitting to IT", then the ticket link.

- **If the ticketing system is down**, ServCat retries for about a day,
  starting at 30 seconds apart and slowing to every 15 minutes.
- **If an attempt might have worked** (a timeout, a server error), ServCat
  looks for the ticket before sending it again. Every ticket carries a
  `servcat-<id>` reference for this: a label in Jira, a tag in
  Freshservice, the last line of the description in GLPI. If a Jira project
  or Freshservice account refuses the label or tag, the ticket is created
  without it and this check can't find it.
- **Webhooks can't be searched**, so a retry may deliver twice. Each carries
  the same `Idempotency-Key` header for the receiver to act on.
- **If the target refuses the ticket**, or it can't be prepared (a broken
  field mapping, no connector set up), it is marked failed and admins get
  one email. Fix and re-send it at `/admin/dispatch`; a corrected target or
  field mapping can be saved to the workflow for future requests too.

Starter-catalog workflows come without a target system, because ServCat
can't know your Jira project or GLPI entity. Until one is set, the first
request for each will appear on the Dispatch page as failed. Set where
tickets go by editing the workflow, or on that page, ticking "Also save
these changes to the workflow".

## After it's submitted

**Status.** A request follows its ticket: "With IT", "IT is working on it",
"Resolved", "Closed", with the ticket number, IT's own name for the status,
and when it last changed. Below it is a timeline of everything that has
happened to the request.

ServCat asks Jira, GLPI and Freshservice itself, using the connection it
already has, so nothing needs setting up. It asks about a ticket that
changed recently every 5 minutes (`TICKET_STATUS_POLL_SECONDS`), slowing to
hourly for a quiet one. Resolved tickets are watched for 30 days, and closed
ones for 7, in case they're reopened.

| Shown as | Jira status category | GLPI | Freshservice |
| --- | --- | --- | --- |
| With IT | To Do | New | Open |
| IT is working on it | In Progress | Processing, Pending | Pending, and any status you added |
| Resolved | Done | Solved | Resolved |
| Closed | Done, if the status is named "Closed" | Closed | Closed |

**Webhooks (optional)** make a change show up within seconds. Set the
secret in `.env`, restart, then point the ticketing system at
`https://<your ServCat>/api/hooks/<system>`:

- **Jira**: System > WebHooks, URL `.../api/hooks/jira`, the "Issue
  updated" event, and `JIRA_HOOK_SECRET` as the secret.
- **Freshservice**: a Workflow Automator rule that triggers a webhook to
  `.../api/hooks/freshservice` when a ticket's status changes, with the
  header `Authorization: Bearer <FRESHSERVICE_HOOK_SECRET>` and the JSON body
  `{"ticket_id": "<the ticket id placeholder>"}`.
- **Your own webhook receiver** can't be asked, so it has to report changes,
  signed with `WEBHOOK_HOOK_SECRET`; see
  [docs/API.md](docs/API.md#reporting-a-tickets-status). Without that,
  requests sent to it are "Completed" as soon as they're delivered.

**Comments.** The requester, approvers and staff can talk on the request.
What they write is also added to its ticket (a private note in
Freshservice), unless `SEND_COMMENTS_TO_TICKETS=false`. Comments written in
the ticketing system don't come back.

**Asking for more information.** An approver can ask instead of deciding.
The request shows "Needs your reply", and the approval's reminder and
expiry stop until the requester answers.

**Withdrawing.** The requester, or an admin, can withdraw a request until it's
resolved. Before it reaches IT, it's simply never sent. After, a comment on
the ticket tells IT; ServCat doesn't close the ticket. It's refused while a
ticket may or may not have got through, and for webhook targets, which can't
be told. Linked requests opened from it (a new hire's laptop, say) are
withdrawn separately.

**Emails.** Requesters hear when a request is received, approved, with IT,
and resolved, and everyone in a conversation hears about comments; each can
be turned off under "Email settings". Rejections, questions holding up a
request, approvals and failed tickets are always sent.

**Finding requests.** Agents and admins get "All Requests": search by person,
service or ticket number, and filter by status, service, department and
date. "Quiet for" finds open requests nothing has happened to for some
number of days.

## Audit log

`/admin/audit-log` answers who changed something, who approved a request,
and who signed in from where. Entries are never edited or deleted by
ServCat.

- **Admin changes**: users and roles, departments, services, approval
  chains, workflows, organization and routing settings, approver groups,
  and ticket re-sends. Edits show each field before and after; saving a
  form without changing anything records nothing. Self-help checklist edits
  record that the list changed and its new version, not the wording.
- **Decisions**: every approval, rejection (with its reason), expiry,
  question to the requester and withdrawal, listed against the request.
- **Sign-ins**: successful, failed and blocked, password and SSO, plus password
  resets and self-registration.
- **Tickets**: each one delivered or given up on. Retries in between only
  go to the server log.

Filter by person, action (or a whole group, like `approval.*`), type, ID or
date; dates are whole days in the organization's timezone. Clicking what an
entry changed shows everything else recorded about it. "Download as CSV"
exports whatever the filters match, and is itself recorded.

**Tamper check.** Entries are numbered, and each is sealed with a keyed hash
that includes the one before it. If someone edits, removes, inserts or
reorders entries directly in the database, a check says which. It runs at
startup and daily, or from the link on the audit log page; if it finds
anything, every admin page says so and it goes in the server log. Entries
from before the upgrade are sealed as they were found.

- Removing the *oldest* entries is reported but isn't an alarm, so you can
  apply a retention policy.
- Cutting off the *newest* entries and covering it up can only be seen by
  comparing with an earlier check. ServCat remembers the last one while it's
  running, and logs an entry number and fingerprint each time; keep a copy
  elsewhere to compare after a restart. The CSV has both for every entry.

Each sign-in stores `ip`, the address that connected, and `forwarded_for`,
what your reverse proxy said the visitor's address was. Behind a proxy,
`ip` is the proxy, so read `forwarded_for`. Anyone who can reach ServCat
without going through the proxy can put anything in `forwarded_for`.

## Retention

`/admin/retention` sets how many months to keep requests after they close:
one rule each for ordinary requests, troubleshooting and urgent ones, and
one for forms that were started but never submitted. A blank rule keeps them
forever, which is how it starts. ServCat applies the rules every hour, and
asks before saving any that would clear something right away.

- **Deleted for good**: answers, attached files, comments, approvers'
  comments and the ticket's text.
- **Kept**: which service, who asked, when, who approved, how it ended, and
  the ticket number.
- **Holds**: an admin can put a request on hold from its own page, with a
  reason (a lawsuit, an audit, a public information request). It's kept until
  the hold is lifted, whatever the rules say.
- **Not touched**: the audit log, which repeats approvers' and withdrawal
  reasons; the ticketing system's own copy; and backups, which age out by
  themselves (`BACKUP_KEEP`). After restoring an old backup, the rules clear
  the same requests again within the hour.

Clearing, holds and rule changes are all in the audit log.

**Choosing the numbers** is up to your records officer. For Texas local
governments, these entries in TSLAC's
[Local Schedule GR](https://www.tsl.texas.gov/slrm/localretention/schedule_gr)
(fifth edition) look closest. No entry is titled "help desk", so have them
confirmed, and check for a newer edition:

| Entry | For | Keep |
| --- | --- | --- |
| GR1075-19 | Repairs and maintenance of facilities, vehicles and equipment | 2 years (the equipment's life, if it's the only repair record) |
| GR5825-01a | Who was given access to a system | 2 years after the access or employment ends |
| GR1050-10a | Keys and ID cards | 2 years after they expire or employment ends |

The last two count from when access *ends*, which ServCat doesn't know; it
counts from when the request closed. If ServCat holds your only record of who
was given access, use a longer rule for ordinary requests, or put those on
hold.

## Monitoring

| Address | Says |
| --- | --- |
| `/health` | `200` while the app is running |
| `/health/ready` | `200` when it can also reach its database and migrations are done, otherwise `503` |
| `/metrics` | Prometheus metrics, for whoever sends `METRICS_TOKEN` as a bearer token; `404` until you set one |

Metrics cover web requests (count and time), ticket deliveries (attempts,
failures and time), what's waiting (tickets, comments, emails, approvals)
and for how long, open requests, and whether the audit log check found
anything. Worth an alert: `servcat_tickets_failed > 0`,
`servcat_ticket_queue_oldest_seconds` over an hour, and
`servcat_audit_log_problem > 0`.

`LOG_FORMAT=json` writes one JSON object per line for a log collector.

## Signing in

Two ways in, both ending in the same access/refresh JWT pair:

- **Local email/password** (`POST /api/auth/login`): always available for
  the bootstrap admin. Self-registration (`POST /api/auth/register`) is
  gated by `org_settings.allow_local_signup`, which defaults to `false` and
  is meant to stay off for orgs relying on SSO; `GET /api/config` exposes
  the current value. The web UI itself doesn't expose a self-registration
  page today (admins create accounts from `/admin/users` instead) -- this
  flag mainly matters if something else calls the JSON API directly.
  Self-service password reset (`POST /api/auth/password-reset/request`
  -> `.../confirm`, or the web UI's `/forgot-password` ->
  `/reset-password` pages) is available whenever `SMTP_HOST`/
  `SMTP_FROM_ADDRESS` are configured (see `.env.example`) -- a single-use, 30-minute token (`password_resets`,
  hashed the same way as `sessions.refresh_token_hash`) is emailed to the
  account, and redeeming it revokes all of that user's existing sessions.
- **Microsoft Entra ID (Azure AD) SSO** (`GET /api/auth/sso/login` ->
  `/api/auth/sso/callback` -> `POST /api/auth/sso/token`): this server is
  the confidential OAuth client (holds the client secret) and validates the
  ID token itself (signature via Entra ID's JWKS, issuer, audience, nonce)
  before provisioning a local user. See `crates/server/src/sso.rs` for the
  full flow, and `AppConfig::from_env` for the five `AZURE_*`/
  `SSO_FRONTEND_REDIRECT_URL` vars that enable it.

  A first-time sign-in matches or creates the local `User` row:
  `external_idp_subject` if this person has signed in before; otherwise by
  email, linking a password-less account an admin pre-created for them;
  otherwise auto-provisioning a new `requester` account, plus any roles
  their groups give (see "Microsoft directory"). Auto-provisioning
  is safe here because Entra ID (via app assignment / conditional access)
  is what actually gates who can complete a login at all, a materially
  different trust boundary than the local self-registration path.

  The callback redirects the browser to `SSO_FRONTEND_REDIRECT_URL` with a
  short-lived, single-use `?code=...`. For the built-in web UI, point that
  var at this server's own `/login/sso/complete`, which redeems the code and
  sets the same session cookie a local login would (see "The web UI" above);
  `POST /api/auth/sso/token` is what a separate JS/Tauri client would call
  instead if one is ever built against the JSON API directly.

**Requiring Microsoft sign-in.** With "Require Microsoft sign-in" on
(`/admin/settings`), passwords only work for accounts marked as emergency
accounts at `/admin/users`, for when Microsoft sign-in is down.
Self-registration and password reset are off for everyone else, and new
users can be added without a password. Turning it on:

- needs SSO configured and at least one emergency account that is an admin
  and has a password; the last one can't then be deactivated, demoted or
  unmarked
- signs everyone else out, including people who already used SSO. Pages
  already open can work for up to 15 more minutes.

Anything that signs in to the API with a password needs its account marked
too.

**Sign-in limits.** Failed password sign-ins are counted, and too many
block further ones, even with the right password:

| Failures | Counted over | What is blocked |
| --- | --- | --- |
| 5 on one account from one address | 24 hours | that account from that address |
| 20 on one account from anywhere | 24 hours | that account |
| 100 from one address on any account | 1 hour | that address |

The first block lasts 1 minute; each further failure doubles it, up to 15.
Nothing needs an admin to unlock. Signing in successfully, or resetting the
password by email, clears an account's count. The 20-failure limit means a
determined stranger can keep someone's *password* sign-in blocked; SSO is
never affected. Failed attempts and the start of each block are in the
audit log.

## Organization branding

`org_settings` (a singleton row) holds the org's display name and an
optional org-wide seal/logo; `departments.logo_url` optionally overrides it
per department. `GET /api/config` is public (no auth) so a not-yet-logged-in
frontend can render both before login; `PATCH /api/admin/settings`,
`POST`/`DELETE /api/admin/settings/logo` (org-wide), and
`POST`/`DELETE /api/departments/{id}/logo` (per-department) are admin-only.
Uploads are raw image bytes (PNG/JPEG/SVG/WebP, 5MB max) with `Content-Type`
set accordingly, not `multipart/form-data`, and are written under
`UPLOADS_DIR` (bind-mounted to a Docker volume so they survive a redeploy)
and served back from `/uploads/...`.

`APP_NAME`/`ALLOW_LOCAL_SIGNUP` env vars only seed `org_settings` the first
time the server starts against a fresh database; change them afterwards via
`PATCH /api/admin/settings`, not by editing `.env` and restarting.

`org_settings.timezone` (an IANA name, e.g. `America/Chicago`; defaults to
`UTC`) is admin-editable the same way, from `/admin/settings` or
`PATCH /api/admin/settings`, and controls only how timestamps are *displayed* --
in the web UI (requests/approvals lists) and in approval notification
emails. Every timestamp is still stored and passed between components in
UTC; changing this setting is always safe and has no effect on connector
payloads, the audit log, or anything else on-disk.

## Known limitations

- **Notifications**: `ApprovalNotifier` emails the approver via SMTP
  (`SmtpNotifier`, backed by the shared `Mailer`) when `SMTP_HOST`/
  `SMTP_FROM_ADDRESS` are configured (see `.env.example`); otherwise it
  falls back to `LoggingNotifier`, which only writes to the server log.
  Slack/Teams are still unwired -- nothing in the approval flow depends on
  notification actually succeeding either way. The same `Mailer` also backs
  self-service password reset (see "Signing in" above), so both
  features come online together once SMTP is configured.
- **Approver fan-out**: `ApproverResolution::RoleInDepartment` picks the
  first matching active user rather than creating a multi-approver queue.
  This only affects hand-built `WaitForApproval` steps; approval chains do
  offer a group step to everyone in the group.
- **Child tickets**: "Fulfillment tasks" are labelled lines in one ticket,
  not separate tickets per queue; the workflow engine dispatches one
  ticket per `SubmitTicket` step.
- **Attachments in the target system**: an attached file is linked from
  the ticket body (served to staff after sign-in), not uploaded to
  Jira/GLPI/Freshservice as an attachment.
- **Retention is per kind of request**, not per service.
- **Comments go one way**: from ServCat to the ticket, not back.
- **Requests from before status syncing** stay "Completed"; only tickets
  created since are followed.
- **Field groups** are edited as JSON in the workflow builder.
- **Roles from Entra ID change only at sign-in.** Someone removed from a
  group keeps the role until they next sign in, up to 14 days or longer if
  they use ServCat regularly. To end it now, remove the role on the Users
  page. Disabled accounts don't wait for this; the sync signs them out.
