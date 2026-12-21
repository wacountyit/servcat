# API reference

The JSON API lives under `/api`, relative to `SERVER_BIND_ADDR` (Docker: the
host port from `.env`'s `APP_PORT`) -- `/health` and `/uploads/{*path}` are
the only exceptions, kept unprefixed for the Docker healthcheck and simple
asset URLs. Auth-protected routes take a `Bearer` access token; admin-only
routes additionally require the `admin` role. The web UI (see
[FEATURES.md](../FEATURES.md)) is a separate set of page routes at the site root that authenticate
via a session cookie instead, and isn't listed here.

| Method | Path | Auth | Purpose |
| --- | --- | --- | --- |
| GET | `/health` | none | liveness check |
| GET | `/api/config` | none | org name, seal, `allow_local_signup`, `sso_enabled`, `sso_only` |
| GET | `/uploads/{*path}` | none | serves uploaded org/department seals (never `intake/` attachments) |
| POST | `/api/auth/login` | none | local email/password login; `429` with `Retry-After` after too many failures |
| POST | `/api/auth/register` | none | local self-registration, 403 unless `allow_local_signup`, or if `sso_only` |
| POST | `/api/auth/refresh` | none | rotate a refresh token for a new access/refresh pair (the old one works for another 60 seconds) |
| POST | `/api/auth/logout` | none | revoke a refresh token |
| POST | `/api/auth/password-reset/request` | none | email a reset link if `email` has a local-password account; 404 if no `Mailer` is configured |
| POST | `/api/auth/password-reset/confirm` | none | redeem a reset token for a new password, revoking existing sessions |
| GET | `/api/auth/sso/login` | none | redirects to Microsoft Entra ID |
| GET | `/api/auth/sso/callback` | none | Entra ID's redirect target; provisions/links the user |
| POST | `/api/auth/sso/token` | none | exchanges a one-time handoff code for a token pair |
| GET | `/api/users/me` | user | current user's profile |
| GET | `/api/users` | admin | list users |
| POST | `/api/users` | admin | create a user (local or pre-provisioned for SSO) |
| PATCH | `/api/users/{id}` | admin | update a user; `roles` replaces their role set (legacy single `role` still accepted); `break_glass` marks an emergency account |
| POST | `/api/users/{id}/deactivate` | admin | deactivate a user and revoke their sessions |
| GET | `/api/departments` | user | list departments |
| POST | `/api/departments` | admin | create a department |
| PATCH | `/api/departments/{id}` | admin | update a department |
| DELETE | `/api/departments/{id}` | admin | delete a department |
| POST | `/api/departments/{id}/logo` | admin | upload a department seal (raw image bytes) |
| DELETE | `/api/departments/{id}/logo` | admin | remove a department seal |
| PATCH | `/api/admin/settings` | admin | update org name, `allow_local_signup`, `sso_only`, `timezone` |
| POST | `/api/admin/settings/logo` | admin | upload the org-wide seal |
| DELETE | `/api/admin/settings/logo` | admin | remove the org-wide seal |
| GET/POST | `/api/catalog` | user/admin | list or create catalog items |
| PATCH | `/api/catalog/{id}` | admin | update a catalog item (including `kind`: `request`/`troubleshooting`/`urgent`) |
| POST | `/api/catalog/{id}/deactivate` | admin | deactivate a catalog item |
| GET | `/api/catalog/{id}/checklist` | user | the item's self-help checklist, whether it gates requests, and your saved progress (records a `viewed` event) |
| PUT | `/api/catalog/{id}/checklist` | admin | replace the checklist (`intro_text`, `active`, `items`, `bypasses`); bumps its version |
| POST | `/api/catalog/{id}/checklist/progress` | user | save checked item ids for the current version |
| GET | `/api/catalog/{id}/checklist/report` | admin | views, completions, submissions, bypasses, deflection rate (`?days=`, default 90) |
| GET/POST | `/api/workflow-definitions` | admin | list or create workflow definitions |
| POST | `/api/workflow-definitions/{id}/publish` | admin | publish a definition |
| POST | `/api/workflow-definitions/{id}/unpublish` | admin | unpublish a definition |
| GET/POST | `/api/instances` | user | list your instances, or start a new one (`self_help` attestation required for a gated troubleshooting item, else 422) |
| GET | `/api/instances/{id}` | user | fetch one instance (requester/approver/agent/admin only); `status` is `submitting` while its ticket is queued or being retried, then `completed`, or `failed` |
| POST | `/api/instances/{id}/answers` | user | `{field_key, value}` for a question step or `{values: {...}}` for a group step; 422 with `field_errors` on validation failure |
| POST | `/api/instances/{id}/uploads/{field_key}` | user | attach a file (raw body, optional `X-Filename`) to a `file` field on the current step; submit the returned `upload_id` as its answer |
| GET | `/api/instances/{id}/files/{upload_id}` | user | download an attachment (requester/agent/admin only) |
| GET | `/api/approvals` | user | approvals you may decide now (yours, plus a head's while you're their active delegate) |
| POST | `/api/approvals/{id}/decide` | user | approve or reject (`comment` required to reject; never your own request) |
| GET/PUT | `/api/catalog/{id}/approval-steps` | user/admin | a service's approval chain, e.g. `{"steps": ["manager", "department_head", "finance"]}` |
| PATCH | `/api/departments/{id}/head` | admin | set head, delegate, `delegation_active` |
| GET | `/api/departments/{id}/members` | admin | users in the department |
| GET | `/api/admin/routing-issues` | admin | users/departments whose approvals can't be routed, by reason |
| PUT | `/api/admin/routing-settings` | admin | fallback group, support contact, head escalation, reminder days, delegate escalation |
| GET/POST | `/api/approver-groups` | admin | list (with members) or create approver groups |
| PUT | `/api/approver-groups/{id}/members` | admin | replace a group's members |
| GET | `/api/audit-log` | admin | paginated audit trail, newest first (`?page=`, `?page_size=`; filters `actor` (user id or `system`), `action` (exact, or `approval.*`), `entity_type`, `entity_id`, `from`, `to` as `YYYY-MM-DD`) |
| GET | `/api/audit-log/check` | admin | check for tampering: `problem_count`, `problems`, and the `latest` entry's `seq` and `hash` |

Answering the last question, or approving the last step, returns as soon as
the ticket is queued: the instance comes back as `submitting`, not
`completed`. Poll `GET /api/instances/{id}` to see it delivered.
