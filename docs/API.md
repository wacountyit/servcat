# API reference

The JSON API lives under `/api`, relative to `SERVER_BIND_ADDR` (Docker: the
host port from `.env`'s `APP_PORT`) -- `/health`,
`/health/ready`, `/metrics` and `/uploads/{*path}` are the only exceptions,
kept unprefixed for monitoring and simple asset URLs. Auth-protected routes take a `Bearer` access token; admin-only
routes additionally require the `admin` role. The web UI (see
[FEATURES.md](../FEATURES.md)) is a separate set of page routes at the site root that authenticate
via a session cookie instead, and isn't listed here.

| Method | Path | Auth | Purpose |
| --- | --- | --- | --- |
| GET | `/health` | none | liveness check |
| GET | `/health/ready` | none | `503` unless the database is reachable and migrated |
| GET | `/metrics` | `METRICS_TOKEN` | Prometheus metrics; `404` unless the token is set |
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
| GET/PUT | `/api/users/me/notifications` | user | which optional emails you get: `submitted`, `approved`, `ticket_created`, `resolved`, `comment`, each `true` or `false` |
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
| GET | `/api/catalog/{id}/visibility` | admin | who sees it: `{"department_ids": [], "roles": []}`, or `null` for everyone |
| PUT | `/api/catalog/{id}/visibility` | admin | change that |
| GET/POST | `/api/workflow-definitions` | admin | list every version (`?published_only=true`), or start a new workflow as a draft; 409 if the name is taken |
| GET | `/api/workflow-definitions/{id}` | admin | one version |
| POST | `/api/workflow-definitions/{id}/draft` | admin | the workflow's draft, copied from this version if there isn't one |
| PUT | `/api/workflow-definitions/{id}` | admin | save a draft; send back its `revision`, 409 if it has changed since |
| DELETE | `/api/workflow-definitions/{id}` | admin | discard a draft |
| POST | `/api/workflow-definitions/{id}/copy` | admin | start a new workflow from this version: `{"name"}` |
| GET | `/api/workflow-definitions/{id}/diff` | admin | what changed since version `?from={id}` |
| POST | `/api/workflow-definitions/{id}/publish` | admin | use this version, and move the workflow's services to it; 400 with the reasons if it wouldn't work |
| POST | `/api/workflow-definitions/{id}/unpublish` | admin | stop offering the workflow; 409 if a service uses it |
| POST | `/api/workflow-definitions/preview` | admin | the ticket a definition would send, for sample `answers`; saves and sends nothing |
| POST | `/api/workflow-definitions/test-ticket` | admin | same body, but creates the ticket |
| GET/POST | `/api/instances` | user | list your instances, or start a new one (`self_help` attestation required for a gated troubleshooting item, else 422) |
| GET | `/api/instances/{id}` | user | fetch one instance (requester/approver/agent/admin only); `status` is `submitting` while its ticket is queued or being retried, then follows the ticket: `submitted`, `in_progress_it`, `resolved`, `closed` (or `completed` if it can't be followed), or `failed` |
| POST | `/api/instances/{id}/answers` | user | `{field_key, value}` for a question step or `{values: {...}}` for a group step; 422 with `field_errors` on validation failure |
| POST | `/api/instances/{id}/uploads/{field_key}` | user | attach a file (raw body, optional `X-Filename`) to a `file` field on the current step; submit the returned `upload_id` as its answer |
| POST | `/api/instances/{id}/withdraw` | user | withdraw your request, or any as an admin (`{"reason": ...}`, optional); 409 if it has ended, may be on its way to IT, or IT can't be told |
| GET | `/api/instances/{id}/timeline` | user | what has happened to it, oldest first, comments included |
| POST | `/api/instances/{id}/comments` | user | add `{"comment": ...}`; from the requester, this also answers an approver's question |
| GET | `/api/instances/{id}/files/{upload_id}` | user | download an attachment (requester/agent/admin only) |
| GET | `/api/approvals` | user | approvals you may decide now (yours, plus a head's while you're their active delegate) |
| POST | `/api/approvals/{id}/decide` | user | approve or reject (`comment` required to reject; never your own request) |
| POST | `/api/approvals/{id}/request-info` | user | ask the requester `{"comment": ...}` and hold the approval until they answer |
| GET/PUT | `/api/catalog/{id}/approval-steps` | user/admin | a service's approval chain, e.g. `{"steps": ["manager", "department_head", "finance"]}` |
| PATCH | `/api/departments/{id}/head` | admin | set head, delegate, `delegation_active` |
| GET | `/api/departments/{id}/members` | admin | users in the department |
| GET | `/api/admin/routing-issues` | admin | users/departments whose approvals can't be routed, by reason; `stranded` requests; and `directory` exceptions while the sync is on |
| PUT | `/api/admin/routing-settings` | admin | fallback group, support contact, head escalation, reminder days, delegate escalation |
| GET | `/api/admin/directory` | admin | directory sync status: whether it's on, the last run, the changes last checked, and both kinds of mapping |
| POST | `/api/admin/directory/check` | admin | work out what a sync would change, without changing it |
| POST | `/api/admin/directory/apply` | admin | apply what was checked and turn the sync on; 409 if nothing was checked or it has changed since |
| POST | `/api/admin/directory/turn-off` | admin | turn the sync off |
| PUT | `/api/admin/directory/role-mappings` | admin | replace the list of `{"claim_value", "role", "description"}` |
| PUT | `/api/admin/directory/departments` | admin | `{"directory_name", "target"}`; target is `same_name`, `none`, `create` or a department id |
| GET/POST | `/api/approver-groups` | admin | list (with members) or create approver groups |
| PUT | `/api/approver-groups/{id}/members` | admin | replace a group's members |
| GET | `/api/staff/requests` | agent, admin | every submitted request, newest first (`?page=`, `?page_size=`; filters `q`, `state` (`open`, `finished`, `needs_reply` or a status), `item`, `department`, `from`, `to`, `stuck` (days)) |
| GET/POST | `/api/admin/connections` | admin | list connections (never their credentials), or add one: `{"name", "target_system", "url", "account", "token", "app_token", "hook_secret"}` |
| PUT/DELETE | `/api/admin/connections/{id}` | admin | change one (blank credentials are kept), or delete one nothing refers to |
| POST | `/api/admin/connections/{id}/check` | admin | try it now |
| POST | `/api/admin/connections/{id}/enable`, `.../disable` | admin | turn it on or off; 409 while a workflow sends to it |
| POST | `/api/hooks/connections/{id}` | signature | webhooks for a connection set up in ServCat, signed with its own secret |
| POST | `/api/hooks/{target}` | signature | webhooks from `jira`, `freshservice` or `webhook`; 404 unless its secret is set |
| GET/PUT | `/api/admin/retention` | admin | months to keep each kind of request, and what's on hold; saving rules that would clear something now returns `409` unless `"confirm": true` |
| PUT/DELETE | `/api/instances/{id}/hold` | admin | keep a request whatever the rules say: `{"reason"}`; or let it go |
| GET | `/api/audit-log` | admin | paginated audit trail, newest first (`?page=`, `?page_size=`; filters `actor` (user id or `system`), `action` (exact, or `approval.*`), `entity_type`, `entity_id`, `from`, `to` as `YYYY-MM-DD`) |
| GET | `/api/audit-log/check` | admin | check for tampering: `problem_count`, `problems`, and the `latest` entry's `seq` and `hash` |

Answering the last question, or approving the last step, returns as soon as
the ticket is queued: the instance comes back as `submitting`, not
`completed`. Poll `GET /api/instances/{id}` to see it delivered.

## Reporting a ticket's status

If you use the generic webhook target, your receiver can tell ServCat how a
ticket is getting on. Set `WEBHOOK_HOOK_SECRET`, then `POST` to
`/api/hooks/webhook`:

```json
{
  "reference": "servcat-3f0e...",
  "status": "in_progress",
  "status_name": "Waiting for parts",
  "updated_at": "2026-12-21T15:04:05Z"
}
```

- `reference` is the `Idempotency-Key` header the ticket arrived with. Or
  send `ticket_id`, the `id` you answered with.
- `status` is `submitted`, `in_progress`, `resolved` or `closed`.
  `status_name` (optional) is what people see beside it.
- `updated_at` is when it changed. A report no newer than the last one for
  that ticket is ignored.
- Sign the exact bytes of the body with HMAC-SHA256 and send
  `X-Hub-Signature: sha256=<hex>`:

```bash
printf %s "$BODY" | openssl dgst -sha256 -hmac "$WEBHOOK_HOOK_SECRET" -r | cut -d' ' -f1
```

The answer is `{"known_ticket": true}`, or `false` if ServCat sent no such
ticket.
