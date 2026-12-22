//! End-to-end tests through the real router against a real MariaDB.
//! Skipped (each test returns early, passing) unless `TEST_DATABASE_URL`
//! points at a server this test run may create and drop databases on, e.g.
//!
//! ```text
//! docker run -d --name servcat-test-db --tmpfs /var/lib/mysql -e MARIADB_ROOT_PASSWORD=testroot \
//!     -p 127.0.0.1:33307:3306 mariadb:11
//! TEST_DATABASE_URL=mysql://root:testroot@127.0.0.1:33307 cargo test -p servcat-server
//! ```
//!
//! Each test gets its own freshly-migrated database (`servcat_it_<uuid>`),
//! so tests run in parallel without seeing each other's rows, plus a local
//! mock standing in for Jira, GLPI, Freshservice and a webhook receiver
//! that records every payload dispatched to it.

mod approval_chains;
mod audit;
mod audit_tamper;
mod authoring;
mod connections;
mod directory;
mod dispatch;
mod harness;
mod lifecycle;
mod login_limit;
mod operations;
mod retention;
mod roles;
mod security;
mod seeding;
mod self_help_gate;
mod sso_only;
mod structured_forms;
mod ticket_payloads;
mod visibility;
mod web_flows;
