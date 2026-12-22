# Testing

## Automated tests

`cargo test --workspace` runs without a database:

- `crates/workflow-engine`: the graph interpreter (entry step, branches,
  cycle detection, wrong field), answer validation for every field type
  (`validate.rs`: required, options, ISO dates, `show_if`, file type/size
  limits), and labelled-answer formatting (`labels.rs`).
- `crates/connectors`: the Tera field-mapping renderer and the per-target
  ticket body formats (`ticket_body.rs`: Jira ADF, GLPI/Freshservice HTML,
  webhook text).
- `crates/server`: the self-help gate decision (`self_help.rs`), ticket
  text (`ticket_text.rs`), help-text Markdown escaping
  (`web/markdown.rs`), upload sniffing/filename sanitizing
  (`intake_files.rs`), and the starter catalog's content (`catalog_seed.rs`:
  every seeded form answerable, kinds and checklists as specified).

### Workflow editor tests

`scripts/test-ui.sh` runs the workflow builder's and ticket field editor's
scripts in a headless Chrome or Chromium (`CHROME` sets which). The page is
`crates/server/tests-ui/editor.html`. CI runs it in the `ui` job.

### Browser and accessibility tests

`e2e/` drives a real browser with Playwright: building a workflow, requesting
the service, approving it and the ticket arriving; the self-help steps, also
by keyboard and without JavaScript; and
[axe-core](https://github.com/dequelabs/axe-core) on every main page, light
and dark. Give `scripts/test-e2e.sh` an empty database:

```
docker exec servcat-test-db mariadb -uroot -ptestroot -e 'CREATE DATABASE servcat_e2e'
E2E_DOCKER=1 E2E_DATABASE_URL=mysql://root:testroot@127.0.0.1:33307/servcat_e2e scripts/test-e2e.sh
```

`E2E_DOCKER=1` uses Playwright's container (Linux, a 3.6 GB download).
Without it you need Node 22, and `npx playwright install chromium` in `e2e/`
once. CI runs them in the `e2e` job. Axe finds only some accessibility
problems, so the by-hand checks below still matter. ServCat itself needs no
Node.

### Database-backed integration tests

`crates/server/src/integration_tests/` drives the real router (JSON API and
the no-JS web UI) against a real MariaDB, with a local mock standing in for
Jira, GLPI, Freshservice and a webhook receiver. These tests are skipped
(they pass without doing anything) unless `TEST_DATABASE_URL` points at a
server they may create and drop `servcat_it_*` databases on:

```
docker run -d --name servcat-test-db --tmpfs /var/lib/mysql -e MARIADB_ROOT_PASSWORD=testroot \
    -p 127.0.0.1:33307:3306 mariadb:11
TEST_DATABASE_URL=mysql://root:testroot@127.0.0.1:33307 cargo test --workspace
```

They also cover: approval chains (manager -> head -> finance before any
ticket, same-approver skips, head escalation, the fallback group, every
routing problem's specific code, delegates, reminders, rejection, nobody
approving their own request, child requests from a new-hire form),
multi-role permissions on every admin API route and page, role-change
guards, and users/roles surviving migrations 0014-0016 up, down, and up.

`crates/db/tests/` and `crates/approvals/tests/` do the same one level down:
claims that only one worker can win, locks, limits, retention, and who gets
asked to approve. `crates/approvals/tests/email.rs` reads the emails a small
stand-in mail server receives, and needs no database.

They also cover retention (`retention.rs`): what's cleared and kept, holds,
and confirmation; and running it (`operations.rs`): readiness, metrics, and
several copies sharing the work.

They also cover workflow versions (`authoring.rs`: running requests keep
theirs, simultaneous saves, what can't be published), connections
(`connections.rs`: several per system, encryption, which addresses are
refused), and who sees a service (`visibility.rs`).

They also cover sign-in limits (`login_limit.rs`): each limit, simultaneous
guesses, and what lifts a block.

They also cover the audit log (`audit.rs`): an entry for admin changes,
decisions, sign-ins and ticket outcomes, plus filters and CSV export.

They also cover requiring single sign-on (`sso_only.rs`) and noticing changes
to the audit log (`audit_tamper.rs`).

They also cover ticket dispatch (`dispatch.rs`): an outage losing and
duplicating nothing on any connector, a ticket created despite an error, a
crash mid-send, interrupted requests, and fixing and re-sending failures.

They also cover life after submission (`lifecycle.rs`): following tickets in
each system, webhook signatures and replays, withdrawing at every stage,
questions that hold an approval, comments, emails, and the staff list.

They also cover the Microsoft directory (`directory.rs`) against a stand-in
for Entra ID and Graph: a new hire's first sign-in, checking before applying,
department matching, leavers, mass deactivations being held, Graph failures,
and roles from groups.

They cover: the self-help gate (no attestation, a missing item, a stale
version, an edited checklist, and an unknown bypass all get 422; a complete
attestation or a valid bypass gets 200; urgent/request items are never
gated), the deflection report, group validation and `show_if`, file uploads
(type sniffing, ownership, no public access), the labelled answers and
attestation in every connector's dispatched payload, the no-JS checklist
and intake flows, the admin checklist editor, seeding idempotency and the
upgrade path for existing installs, and the New Employee form end to end.
CI runs them in the `integration` job, and so do releases and image builds.

Migrations 0011+ are reversible; to check a round trip by hand against a
scratch database, apply every `*.sql` except `*.down.sql` in order, then the
`*.down.sql` files in reverse, then the `*.up.sql` files again (or use
`scripts/migrate.sh revert` / `run`).

## Manual QA checklist

Work through this after any change touching auth, uploads, org settings,
or the Docker/install tooling. Use `curl` or Postman against the running
API; there is no frontend in this repo yet to click through.

### Deployment

- [ ] `./install.sh` completes without errors on a machine with nothing
      set up yet, and `docker compose ps` shows `servcat-db` and
      `servcat-app` both healthy.
- [ ] On a machine that already has something listening on 8080 and/or
      3306 (e.g. `python3 -m http.server 8080` and a local MySQL/MariaDB),
      `install.sh` detects both, offers the next free port for each, and
      the resulting `.env`'s `DATABASE_URL` uses the chosen `DB_PORT` (not
      3306) -- `scripts/migrate.sh` should still connect successfully.
      Re-running `install.sh` against an `.env` from before `DB_PORT`
      existed backfills it and fixes up `DATABASE_URL` to match, without
      re-prompting for anything already recorded.
- [ ] `curl http://localhost:$APP_PORT/health` returns `{"status":"ok"}`.
- [ ] `curl http://localhost:$APP_PORT/config` returns the seeded
      `app_name` and `allow_local_signup` from `.env`.
- [ ] Change a source file, run `docker compose up -d --build`, and
      confirm (`docker compose ps`) that `servcat-db`'s uptime is
      undisturbed while `servcat-app` recreates. This is the "minimal
      downtime redeploy" the whole Docker setup exists for.
- [ ] `scripts/migrate.sh info` reports all migrations applied; run it
      against a fresh database too, to confirm they apply cleanly in
      order from empty.
- [ ] `scripts/backup-db.sh` makes two files, `scripts/check-backup.sh` says
      OK, and `scripts/restore-db.sh` on a test copy brings back a deleted
      request and its attachment.
- [ ] After enabling the timers, `systemctl list-timers 'servcat*'` shows
      both, and starting each service by hand succeeds.
- [ ] From a second machine on the same network, confirm the app is
      reachable on the host's real IP and port (not just `localhost`); if
      not, check the host firewall (see the port-forwarding note in
      ARCHITECTURE.md).

### Local authentication

- [ ] Logging in as the bootstrap admin (`POST /auth/login`) returns an
      access token, a refresh token, and the expected `user` profile.
- [ ] Five wrong passwords through your real proxy block that account from
      your address ("Try again in 1 minute"), while a colleague on another
      machine can still sign in, and so can you after the minute is up.
- [ ] `POST /auth/register` returns 403 while `allow_local_signup` is
      `false` (the default).
- [ ] After `PATCH /admin/settings {"allow_local_signup": true}` as an
      admin, `POST /auth/register` succeeds with a new email, and fails
      with 409 on a duplicate email.
- [ ] `POST /auth/register` rejects a password under 12 characters.
- [ ] `POST /auth/refresh` with a refresh token that was already exchanged
      over a minute ago fails.
- [ ] Stay signed in past the access token's lifetime (15 minutes), then
      restore several ServCat tabs at once: none lands on the login page.
- [ ] `POST /auth/logout` followed by another `POST /auth/refresh` with
      the same token fails.
- [ ] Deactivate a user (`POST /users/{id}/deactivate`) while they hold a
      still-unexpired access token, then confirm their next request with
      that token gets 401. `is_active` is re-checked on every request, so
      this should be immediate, not wait out the token's TTL.
- [ ] With SMTP configured, `POST /auth/password-reset/request` for a real
      local account emails a working `/reset-password?token=...` link;
      for a nonexistent email, an SSO-only account, or a deactivated
      account, it responds identically (202) but sends nothing.
- [ ] `POST /auth/password-reset/confirm` with that token sets the new
      password (confirm you can log in with it), and a second confirm
      with the same token fails (single-use). An old refresh token from
      before the reset should no longer work afterwards.
- [ ] With SMTP unset, `POST /auth/password-reset/request` returns 404,
      and the web UI hides the "Forgot your password?" link and redirects
      `/forgot-password` to `/login`.

### SSO (once Microsoft Entra ID is configured)

- [ ] `GET /auth/sso/login` redirects to
      `login.microsoftonline.com/<tenant>/oauth2/v2.0/authorize` with your
      client id and a `code_challenge`.
- [ ] Completing a real Entra ID login redirects back to
      `SSO_FRONTEND_REDIRECT_URL?code=...`, and `POST /auth/sso/token`
      with that code returns a token pair.
- [ ] A second `POST /auth/sso/token` with the same code fails (single-use).
- [ ] A brand-new Entra ID identity (no existing user by subject or email)
      auto-provisions a `requester`.
- [ ] An admin-created user with just an email (no password, no
      `external_idp_subject`) gets linked, not duplicated, on that
      person's first SSO login with the matching email.
- [ ] An Entra ID login whose email matches a user already linked to a
      *different* subject is rejected (409), not silently reassigned.
- [ ] Without `AZURE_TENANT_ID`/etc. set at all, `/auth/sso/*` routes
      return 404 rather than panicking, and `GET /config` reports
      `sso_enabled: false`.

### Microsoft directory (needs a real tenant)

- [ ] With `User.Read.All` (application) and admin consent, "Check for
      changes now" at `/admin/directory` lists people, and says how many have
      a manager. If it says managers couldn't be read, Microsoft may also
      want `Directory.Read.All`.
- [ ] Departments, managers and job titles in the list are right. Nothing
      has changed until you apply it.
- [ ] A new person's first sign-in gives them their department and manager.
- [ ] Map a group to a role: its members have the role after signing in, and
      lose it at the next sign-in after leaving the group.
- [ ] Disable a test account in Entra ID: it's deactivated here and signed
      out within 6 hours, or as soon as you check for changes and apply them.

### Organization branding

- [ ] `GET /config` works with no `Authorization` header at all.
- [ ] `PATCH /admin/settings` as a non-admin returns 403.
- [ ] `POST /admin/settings/logo` with a PNG under 5MB succeeds and
      updates `GET /config`'s `logo_url`; the previous file (if any) is
      gone from `UPLOADS_DIR`, not just orphaned.
- [ ] The same upload with an unsupported `Content-Type` (e.g. `text/plain`)
      or a file over 5MB is rejected.
- [ ] `DELETE /admin/settings/logo` clears `logo_url` and removes the file.
- [ ] Repeat the last three checks against
      `POST`/`DELETE /departments/{id}/logo` for a department seal.
- [ ] `PATCH /admin/settings {"timezone": "America/Chicago"}` succeeds and
      the requests/approvals lists in the web UI immediately show times
      shifted accordingly (with a `CST`/`CDT` suffix); a bogus value like
      `"Not/AZone"` is rejected with 400 both from the JSON API and from
      `/admin/settings`'s form (re-rendered with an inline error, not a
      generic error page). A non-admin gets 403.

### Audit log

- [ ] Sign in through your real reverse proxy: the `auth.login` entry's
      `forwarded_for` is your own address.
- [ ] Approve a request, edit a service, and sign in with a wrong password:
      all three are at the top of `/admin/audit-log`, with the right person
      and, for the edit, the old and new values.
- [ ] Filter by a person and a date, then download the CSV: it opens in
      Excel and holds the same entries.
- [ ] `/admin/audit-log` and `GET /api/audit-log` both return 403 for a
      non-admin.
- [ ] With more than one page of entries, `?page=2` shows the next-older
      page and the "Newer"/"Older" links land on the expected pages; an
      out-of-range page (e.g. `?page=9999`) shows an empty table rather
      than erroring.
- [ ] `GET /api/audit-log?page_size=99999` is clamped to the server's max
      page size rather than returning the whole table in one response.

- [ ] On a test copy, change an entry in the database, then follow "a check"
      on the audit log page: it names the entry, and other admin pages warn
      about it.

### Requiring Microsoft sign-in

- [ ] Sign in with Microsoft as an admin *before* turning it on.
- [ ] Mark an emergency admin, turn it on, and check that Microsoft sign-in
      works, an ordinary password doesn't, and the emergency one does.

### Retention (on a test copy)

- [ ] Set a rule that covers an old request: it asks first, says how many,
      and within the hour the request shows only what's meant to be kept, and
      its attachment is gone from the uploads folder.
- [ ] One on hold is untouched.

### Workflow lifecycle

- [ ] Create and publish a `WorkflowDefinition` with at least one branch
      and one approval step, and a catalog item pointing at it.
- [ ] `POST /instances` then `POST /instances/{id}/answers` walks the
      instance through `AwaitingAnswer` -> `AwaitingApproval` and creates a
      `pending_approvals` row for the expected approver.
- [ ] `POST /approvals/{id}/decide` as someone who is *not* the resolved
      approver returns 403.
- [ ] Approving advances the instance to ticket dispatch (check the
      `tickets` row and, for the webhook connector, that the configured
      URL actually received the rendered payload); rejecting ends the
      instance as `rejected` without dispatching anything.
- [ ] An expired approval (set a short `timeout_seconds` in the workflow
      definition to test this quickly) gets picked up by the background
      poller within its polling interval and the instance reflects that
      without any manual intervention.
- [ ] A workflow whose `target_system` has no configured connector gives a
      `failed` ticket and request, listed at `/admin/dispatch`; the person
      who submitted or approved it sees no error.

### Ticket dispatch (against your real ticketing system)

- [ ] Point the connector's URL somewhere unreachable and submit a request:
      it stays "Submitting to IT" and appears under Waiting on
      `/admin/dispatch`. Restore the URL and restart: it is delivered once.
- [ ] The created ticket carries its `servcat-...` reference (Jira label,
      Freshservice tag, end of the GLPI description), and searching the
      ticketing system for it finds the ticket.
- [ ] Break a field mapping, submit, then fix and re-send it from
      `/admin/dispatch`. With SMTP on, admins got one email about it.

### After submission (against your real ticketing system)

The tests use stand-ins for Jira, GLPI and Freshservice, so check these once
with yours.

- [ ] Move a ticket to in progress, then resolved. The request follows within
      about 5 minutes, and with a webhook set up, within about 15 seconds.
- [ ] Comment on a request: it appears on the ticket. In Freshservice it's a
      private note.
- [ ] Withdraw a request that has a ticket: the ticket gets a comment saying
      so, and stays open.
- [ ] With SMTP on, one request sends "Request received", "With IT" and
      "Resolved" emails with working links.

### Workflows and connections

- [ ] Edit a workflow a service uses, save, and check the listed changes.
      Publish it: a new request asks the new questions, one started before
      still asks the old ones.
- [ ] In the editor, reorder, connect and delete steps with the mouse and
      with only the keyboard. Deleting a step others lead to asks first.
- [ ] Add a connection to your real ticketing system: it says "Yes" under
      "Working?", and "No" with a reason after you change its token to a
      wrong one.
- [ ] Send a test ticket from the editor to a sandbox project. Its fields
      match the preview.
- [ ] Limit a service to one department, and check with someone outside it.

### Self-help checklists and structured forms

Automated coverage is above; these need a real browser and screen reader:

- [ ] On a troubleshooting item (e.g. Password Reset), Request is disabled
      with "Complete all steps above to continue"; checking boxes updates
      "N of M done" and a screen reader announces it (aria-live); the
      button enables once every required step is checked; a refresh keeps
      the checks.
- [ ] Every checkbox, "How?" toggle, "None of these apply to me", and
      bypass button is reachable and operable with the keyboard alone.
- [ ] With JavaScript disabled: "Save my progress" re-renders the page with
      Request enabled, and Request then starts the request.
- [ ] On the New Employee form, "Employee's mobile phone number" appears
      only after answering Yes (with JS), or is shown with an "Only needed
      if..." hint (without JS); a missing answer shows the error summary,
      which takes focus, with links to each field.
- [ ] The ID photo upload rejects a non-image renamed to `.jpg`, and the
      attached photo opens from "Submitted answers" for the requester and
      an agent, but not for another requester or at `/uploads/intake/...`.
- [ ] On an existing install, "Load starter catalog" reports upgraded
      items, and an item you'd edited (its kind, copy, or checklist) is
      left as you had it.
- [ ] A dispatched ticket in your real Jira/GLPI/Freshservice shows the
      "Request details", "Fulfillment tasks", and "Self-help steps
      confirmed by requester" sections readably.

### Approval notifications

- [ ] With `SMTP_HOST`/`SMTP_FROM_ADDRESS` unset, triggering an approval
      only logs it (`LoggingNotifier`) -- confirm the startup log warns
      that SMTP isn't configured.
- [ ] With SMTP configured against a real relay (or a local catch-all like
      Mailpit/MailHog for a dry run), triggering an approval actually
      delivers an email to the resolved approver, with a working
      `/approvals` link if `APP_BASE_URL` is set.
- [ ] An approver with a malformed email, or an unreachable/misconfigured
      relay, logs an error but does not fail the approval creation itself
      -- the approval still shows up in `/approvals`.
