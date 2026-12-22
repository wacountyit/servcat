# Security policy

## Reporting a vulnerability

This is an internal government IT tool, not a public bug bounty program.
If you find a security issue:

- Do not open a public issue or pull request describing the vulnerability
  or including exploit details.
- Report it privately to the repository maintainer / your IT security
  team, with enough detail to reproduce it (affected endpoint or file,
  steps, and impact).
- Give a reasonable amount of time to fix it before discussing it anywhere
  more widely, especially if this deployment is reachable outside your own
  network.

_(Fill in an actual contact, e.g. a security distribution list or the
maintainer's work email, before relying on this section.)_

## Supported versions

Pre-1.0: only the `main` branch is supported. There are no maintained
release branches yet; see [CHANGELOG.md](CHANGELOG.md) for what's shipped
so far.

## Security posture

This section summarizes what the codebase actually does today. For the
architecture behind these decisions, see [ARCHITECTURE.md](ARCHITECTURE.md).

**Authentication**

- Local passwords are hashed with Argon2id (`crates/server/src/auth.rs`);
  plaintext never reaches the `db` crate.
- Access tokens are short-lived JWTs (`JWT_ACCESS_TOKEN_TTL_SECONDS`,
  default 900s). Refresh tokens are opaque, rotated on every use, and
  stored only as a SHA-256 hash in `sessions`, so a leaked database dump
  alone does not hand out working refresh tokens. An exchanged token keeps
  working for 60 seconds, so that pages loading at the same time don't sign
  each other out; signing out or revoking ends it immediately.
- Every request re-checks `is_active` against the database, so
  deactivating a user (or a manual logout revoking a refresh token) takes
  effect immediately rather than waiting out a token's TTL.
- SSO (Microsoft Entra ID) validates the ID token's signature against
  Entra ID's live JWKS, its issuer and audience, and a per-login-attempt
  nonce, before trusting any claim in it. The OAuth exchange uses PKCE in
  addition to a confidential client secret.
- Local self-registration (`POST /auth/register`) is off by default
  (`org_settings.allow_local_signup = false`) and independently enforced
  server-side, not just hidden in a frontend.
- Password reset (`POST /auth/password-reset/request`/`.../confirm`) uses
  single-use, 30-minute tokens stored the same way as refresh tokens --
  only a SHA-256 hash in `password_resets`, never the raw value. The
  request endpoint always responds identically (202, or a background
  no-op) whether or not the email has an account, is SSO-only, or is
  deactivated, so it can't be used to enumerate accounts; the whole
  feature is unavailable (404 from the API, hidden/redirected in the web
  UI) unless SMTP is configured, rather than silently accepting requests
  it can't actually deliver on. A successful reset revokes all of that
  user's existing sessions.

**Data handling**

- All database queries are parameterized through sqlx; there is no
  string-built SQL anywhere in the codebase.
- `WorkflowInstance.answers_json` may contain requester-submitted personal
  data. Access is restricted to the requester, the resolved approver(s),
  agents, and admins (`routes/instances.rs`). This project does not
  automatically purge or retire old data; apply your organization's
  records-retention policy to `workflow_instances` and `audit_log`
  yourselves.
- Comments on a request are visible to the same people, and are copied to
  its ticket, where your ticketing system decides who sees them. Set
  `SEND_COMMENTS_TO_TICKETS=false` to keep them in ServCat.
- Credentials of connections set up in ServCat are encrypted in the database
  (AES-256-GCM) with a key made from `CONNECTOR_KEY`, or `JWT_SIGNING_SECRET`
  if that isn't set. A database backup alone doesn't reveal them. **If you
  replace `JWT_SIGNING_SECRET`, set `CONNECTOR_KEY` to its old value**, or
  they must be entered again.
- `audit_log` is append-only at the application layer (nothing updates or
  deletes rows in it), readable at `/admin/audit-log` (admin-only). It
  covers admin changes, approval decisions, sign-ins and ticket outcomes
  (see [FEATURES.md](FEATURES.md#audit-log)). Passwords are never recorded;
  names, email addresses, IP addresses and approval comments are, so your
  retention policy should cover it.
- Changes made to `audit_log` directly in the database are detected, not
  prevented (see [FEATURES.md](FEATURES.md#audit-log)). The key is in the
  server's environment, not the database, so someone who has both (root on
  the host, say) can rewrite history undetected. Copying the check's
  fingerprint, or the server log, to another machine closes that gap.

**Browser hardening**

- Session cookies are `HttpOnly`, `SameSite=Lax`, and `Secure` whenever
  `APP_BASE_URL` is https (override with `COOKIE_SECURE`).
- Every response carries a Content-Security-Policy (own scripts only, no
  framing), `X-Content-Type-Options`, `X-Frame-Options` and
  `Referrer-Policy` (`crates/server/src/routes/mod.rs`). HSTS is not sent by
  the app; set it at the TLS-terminating proxy once HTTPS is permanent.
- The post-login `next` destination is limited to paths on this site.

**Network surface**

- CORS defaults to allowing no cross-origin browser access at all unless
  `CORS_ALLOWED_ORIGINS` is explicitly set; there is no wildcard fallback.
- Connections set up at `/admin/connections` can only reach public addresses
  over https, so an admin account can't be used to probe your network
  (SSRF). The address is checked each time it's connected to, and redirects
  aren't followed. `CONNECTOR_ALLOWED_HOSTS` replaces that rule with a list:
  only those hosts, but private addresses and http are then fine. Connections
  in `.env` aren't restricted.
- Uploaded org/department seals are validated against a fixed content-type
  allowlist (PNG, JPEG, SVG, WebP) and a 5MB size cap
  (`crates/server/src/uploads.rs`), and are served back by a small
  handler that rejects `..`/empty path segments
  (`crates/server/src/routes/uploads.rs`) rather than a general-purpose
  static file server. They are served with a sandboxing CSP, so script
  inside an uploaded SVG can't run as this site.
- `POST /api/hooks/{target}` takes requests without a sign-in, and is off
  until that target's secret is set. Jira's and the generic webhook's must be
  signed with it (HMAC-SHA256); Freshservice sends it as a bearer token,
  since it can't sign. A Jira or Freshservice webhook only makes ServCat look
  the ticket up itself, so a leaked secret can't be used to change a
  request's status. The generic one can.
- Calls to ticketing systems and Entra ID have connect and overall timeouts,
  so an unresponsive one delays a ticket or sign-in instead of hanging it.
- Directory sync needs the Microsoft Graph application permission
  `User.Read.All`: with it, `AZURE_CLIENT_SECRET` can read every user's
  profile in the tenant, so protect it accordingly. ServCat only reads, and
  stores department, manager and job title for people with an account, names
  and addresses of their managers, and the changes each sync made.
- A role mapping can grant `admin`: whoever manages that Entra ID group then
  decides who administers ServCat.

**Known gaps (not yet built)**

- Self-registration and password-reset requests aren't rate-limited (see
  the checklist below). Password sign-ins are
  ([FEATURES.md](FEATURES.md#signing-in)).
- Someone who can reach the app's port from a private address without going
  through the proxy can invent an `X-Forwarded-For`, which gets around the
  per-address sign-in limits. The per-account limit still applies.
- `ApprovalNotifier` emails the approver via SMTP when configured
  (`SMTP_HOST`/`SMTP_FROM_ADDRESS`), otherwise falls back to logging only.
  Either way, nothing in the approval flow depends on a notification
  actually reaching anyone -- a missed or bounced email doesn't block an
  approver from acting via the in-app `/approvals` inbox, but there's also
  no delivery/bounce tracking to audit approver awareness against.
- A backup holds everything people wrote and attached, unencrypted. Its files
  are readable only by the user who made them; protect copies as you do the
  server.

**Releases**

- Docker images and release files are built by GitHub Actions only after the
  server's tests pass, and signed with the workflow's own identity
  ([Sigstore](https://www.sigstore.dev/), no stored key). To check an image
  with [cosign](https://docs.sigstore.dev/cosign/system_config/installation/):

  ```
  cosign verify ghcr.io/wacountyit/servcat:latest \
    --certificate-identity-regexp '^https://github.com/wacountyit/servcat/' \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
  ```

  For a release, use `cosign verify-blob` with the same two options and
  `--bundle SHA256SUMS.sigstore.json SHA256SUMS`, then `sha256sum -c SHA256SUMS`.
- Each comes with a list of what's in it (SBOM). Dependencies are checked for
  known vulnerabilities weekly and on every change; the ones that don't
  affect ServCat are listed with the reason in `.cargo/audit.toml`.

## Backups

`scripts/backup-db.sh` saves the database and the uploaded files to
`/var/backups/servcat` and keeps the newest 14 of each.
`scripts/check-backup.sh` restores the newest into a temporary database with
no network, and fails if it's damaged, incomplete, missing an attachment, or
over 48 hours old.

To back up every night and check every Sunday (change the path in the two
`.service` files first if ServCat isn't in `/srv/docker/servcat`):

```
sudo cp deploy/systemd/servcat-backup* /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now servcat-backup.timer servcat-backup-check.timer
sudo systemctl start servcat-backup.service servcat-backup-check.service
journalctl -u servcat-backup -u servcat-backup-check
```

- **Copy the backups to another machine.** These are on the same disk as the
  database.
- **Keep `.env` somewhere safe too, but not with the backups.** Without
  `JWT_SIGNING_SECRET` (and `AUDIT_LOG_KEY` and `CONNECTOR_KEY`, if set),
  saved connections can't be read and the audit log check fails.
- A failed run shows in `systemctl --failed`. Add an `OnFailure=` unit if you
  want to be told.
- To change a setting, such as `BACKUP_DIR` or `BACKUP_KEEP`, use
  `sudo systemctl edit servcat-backup` and add `Environment=BACKUP_KEEP=30`
  under `[Service]`.

To restore, run `sudo scripts/restore-db.sh <path to the .sql.xz file>`. It
stops ServCat, replaces the database and uploaded files, and starts it again.

## Production hardening checklist

Work through this before exposing a deployment beyond your own machine:

- [ ] Deactivate the bootstrap admin account, or change its password, once
      real admin accounts exist. Admin pages show a reminder until then.
- [ ] With SSO working, turn on "Require Microsoft sign-in" at
      `/admin/settings`. Keep one emergency admin account with a long
      password stored offline; it has no MFA.
- [ ] If you replace `JWT_SIGNING_SECRET`, set `AUDIT_LOG_KEY` to the old
      value at the same time.
- [ ] Terminate TLS in front of this app (Caddy via `install.sh`, or your
      own reverse proxy) before it's reachable outside `localhost`.
      Required for Entra ID's redirect URI regardless.
- [ ] Set `APP_BASE_URL` to the real `https://` address, so session cookies
      are marked `Secure` (startup logs a warning when they aren't).
- [ ] Set `CORS_ALLOWED_ORIGINS` to your actual frontend origin(s) only,
      never a wildcard.
- [ ] Let `install.sh` generate `JWT_SIGNING_SECRET` and the database
      passwords; never reuse the placeholder values from `.env.example`.
- [ ] Configure Microsoft Entra ID SSO and keep `ALLOW_LOCAL_SIGNUP=false`
      unless you specifically intend to allow public self-registration.
- [ ] Turn on directory sync at `/admin/directory`, so people who leave are
      deactivated without anyone remembering to.
- [ ] Keep MariaDB's published port bound to `127.0.0.1` (the default in
      `docker-compose.yml`) or remove the port mapping entirely if you
      don't need host-side `sqlx-cli` access.
- [ ] If the host is on a shared or multi-tenant network, firewall
      everything except the reverse proxy's port; don't rely on the app
      port alone being "not commonly guessed."
- [ ] Make sure sign-in limits see real addresses. Your proxy must send
      `X-Forwarded-For` (the bundled Caddy does; in nginx,
      `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`), and
      the app's own port must not be reachable around it. Without the
      header everyone shares the proxy's address and its limit. Check by
      signing in and looking at `forwarded_for` in `/admin/audit-log`.
- [ ] If local signup or email password reset is on and the site is public,
      rate-limit `/api/auth/register`, `/forgot-password` and
      `/api/auth/password-reset/request` at the proxy: ServCat limits only
      password sign-ins. The stock `caddy:2-alpine` image can't do this; it
      needs the [`caddy-ratelimit`](https://github.com/mholt/caddy-ratelimit)
      plugin or something in front of it. For an internal tool, keeping it
      on your network or VPN is simpler and safer.
- [ ] [Schedule backups](#backups), copy them to another machine, and see
      the check pass once.
- [ ] Agree on `/admin/retention` with your records officer.
- [ ] Keep `/metrics` for your monitoring only, even with its token: block it
      at the proxy if the site is public.
- [ ] Review "Known limitations" in [FEATURES.md](FEATURES.md) before
      depending on any of it operationally.
