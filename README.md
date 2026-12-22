<div align="center">
  <img src="assets/icons/ServCat_Mascot_small.png" width="180" alt="ServCat mascot: a cat in a waistcoat carrying a tray of IT services">

  # ServCat

  [![CI](https://github.com/wacountyit/servcat/actions/workflows/ci.yml/badge.svg)](https://github.com/wacountyit/servcat/actions/workflows/ci.yml)
  [![Release](https://img.shields.io/github/v/release/wacountyit/servcat)](https://github.com/wacountyit/servcat/releases)
  ![Status: pre-1.0](https://img.shields.io/badge/status-pre--1.0-orange)
  ![Rust: stable](https://img.shields.io/badge/rust-stable-blue)
  [![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-green)](LICENSE)
</div>

**A self-hosted IT service catalog that sits in front of the ticketing system you already have.**
People pick a service, answer the right questions, and get the right approvals. ServCat then files
a complete ticket in Jira, GLPI, Freshservice, or anything that accepts a webhook.

One Rust binary and a MariaDB database. No separate frontend to build or deploy.

## Highlights

**For requesters**
- A searchable catalog, with a starter set of common IT services included.
- Self-help steps first for common problems, so easy fixes never become tickets.
- Forms that only ask what's relevant, with file attachments. They work without JavaScript.
- Live status from IT's own ticket, comments, and email updates, without calling the help desk.

**For approvers**
- Approval chains per service: manager, department head, finance, security, or any group.
- Delegates, reminders, and escalation. Nobody can approve their own request.
- Ask the requester a question; the approval waits for the answer.

**For IT**
- Tickets arrive with labelled answers, fulfillment tasks, and the approval trail.
- If the ticketing system is down, tickets wait and are retried without creating duplicates.
- One searchable list of every request, including the ones that have gone quiet.
- A visual workflow builder with drafts, versions, ticket previews and test tickets.
- Services limited to the departments or roles that need them, and self-help deflection reports.
- A searchable, tamper-evident audit log of changes, approvals and sign-ins, with CSV export.
- Answers and attachments cleared on your retention schedule, with holds for records you must keep.
- Departments, managers, roles and leavers kept up to date from Microsoft Entra ID.
- Microsoft Entra ID single sign-on (which you can require), or local accounts.

[FEATURES.md](FEATURES.md) covers all of it, including [what's not there yet](FEATURES.md#known-limitations).

## Install

You need Docker with Compose.

```bash
git clone https://github.com/wacountyit/servcat.git
cd servcat
./install.sh
```

The script generates secrets, asks about HTTPS, email and single sign-on, then starts everything.

**Then, before you announce it:**
1. Sign in as the bootstrap admin and add your departments and users.
2. Fix anything listed under **Admin > Approval routing**.
3. Connect your ticketing system under **Admin > Connections**, or in `.env`. If it's on your own
   network, list its host in `CONNECTOR_ALLOWED_HOSTS` first (see [.env.example](.env.example)).
4. Submit a test request for each service. Starter services
   [need a ticket target set](FEATURES.md#ticket-dispatch) the first time.
5. [Schedule backups](SECURITY.md#backups).
6. Work through the [production checklist](SECURITY.md#production-hardening-checklist).

To upgrade, back up with `scripts/backup-db.sh`, then `git pull` and
`docker compose up -d --build`. Database migrations run on startup.

## Run from source

Needs stable Rust and MariaDB 10.6+.

```bash
cp .env.example .env    # set DATABASE_URL and JWT_SIGNING_SECRET
cargo run -p servcat-server
```

Set `SEED_DEMO_DATA=true` and `DEMO_USER_PASSWORD` to try it with a ready-made approval chain.

## Documentation

| Read this | For |
| --- | --- |
| [FEATURES.md](FEATURES.md) | Every feature, how it behaves, and known limitations |
| [docs/API.md](docs/API.md) | The JSON API |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the code is organized and why |
| [SECURITY.md](SECURITY.md) | Security posture, production checklist, reporting a vulnerability |
| [TESTING.md](TESTING.md) | Automated tests and the manual QA checklist |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Dev setup, conventions, and how to propose changes |
| [CHANGELOG.md](CHANGELOG.md) | What changed in each version |

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified version for others over a network, you must
offer them its source.
