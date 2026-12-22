//! The repositories against a real MariaDB. Skipped (passing) without
//! `TEST_DATABASE_URL`; see TESTING.md.

use chrono::{Duration, Utc};
use serde_json::json;
use servcat_db::{
    Pool, lock,
    repositories::{
        approvals, approver_groups, audit, audit_chain, catalog, departments, instances,
        login_limits::{self, Attempt, Limit},
        request_events, retention, sso_pending, tickets, users, workflow_definitions,
    },
};
use servcat_model::{
    ApprovalStatus, AuditFilter, InstanceStatus, NewAuditLogEntry, NewDepartment,
    NewServiceCatalogItem, NewUser, NewWorkflowDefinition, RetentionClass, RetentionRules, Role,
    ServiceKind, TargetSystem, User, WorkflowGraph, WorkflowInstance,
};
use uuid::Uuid;

/// A freshly migrated database, dropped by `finish`.
struct Db {
    pool: Pool,
    server: Pool,
    name: String,
}

impl Db {
    async fn setup() -> Option<Db> {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("TEST_DATABASE_URL not set; skipping database-backed test");
            return None;
        };
        let url = url.trim_end_matches('/');
        let server = Pool::connect(url).await.unwrap();
        let name = format!("servcat_db_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&server)
            .await
            .unwrap();
        audit_chain::set_key("db-test-audit-key-db-test-audit-key");
        let pool = servcat_db::connect_and_migrate(&format!("{url}/{name}"))
            .await
            .unwrap();
        Some(Db { pool, server, name })
    }

    async fn finish(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP DATABASE {}", self.name))
            .execute(&self.server)
            .await
            .unwrap();
    }

    async fn sql(&self, query: &str) {
        sqlx::query(query).execute(&self.pool).await.unwrap();
    }

    async fn user(&self, name: &str) -> User {
        let new = NewUser {
            email: format!("{name}@example.com"),
            display_name: name.into(),
            password: None,
            external_idp_subject: None,
            department_id: None,
            manager_user_id: None,
            roles: vec![Role::Requester],
            role: None,
        };
        users::create(&self.pool, &new, None).await.unwrap()
    }

    /// A request for a service of its own, still being filled in.
    async fn request(&self, requester: &User) -> WorkflowInstance {
        let definition = workflow_definitions::create(
            &self.pool,
            &NewWorkflowDefinition {
                name: Uuid::new_v4().to_string(),
                graph: WorkflowGraph {
                    entry_step_id: "a".into(),
                    steps: vec![],
                },
                field_mapping: None,
                target_system: None,
                connector_id: None,
            },
            requester.id,
        )
        .await
        .unwrap();
        let item = catalog::create(
            &self.pool,
            &NewServiceCatalogItem {
                slug: None,
                name: "Laptop".into(),
                description: None,
                summary: None,
                details: None,
                approval_label: None,
                target_value: None,
                target_unit: None,
                category: None,
                kind: ServiceKind::Request,
                icon: None,
                sort_order: 0,
                workflow_definition_id: definition.id,
            },
            requester.id,
        )
        .await
        .unwrap();
        instances::create(&self.pool, definition.id, item.id, requester.id, "a", None)
            .await
            .unwrap()
    }

    async fn status(&self, id: Uuid) -> InstanceStatus {
        let found = instances::get_by_id(&self.pool, id).await.unwrap();
        found.unwrap().status
    }
}

#[tokio::test]
async fn migrations_are_reported_as_applied() {
    let Some(db) = Db::setup().await else { return };
    assert!(servcat_db::migrations_applied(&db.pool).await.unwrap());
    db.sql("UPDATE _sqlx_migrations SET success = FALSE ORDER BY version DESC LIMIT 1")
        .await;
    assert!(!servcat_db::migrations_applied(&db.pool).await.unwrap());
    db.finish().await;
}

#[tokio::test]
async fn an_approval_is_decided_once_and_settles_its_siblings() {
    let Some(db) = Db::setup().await else { return };
    let (asker, one, two, outsider) = (
        db.user("asker").await,
        db.user("one").await,
        db.user("two").await,
        db.user("outsider").await,
    );
    let request = db.request(&asker).await;
    let waiting = InstanceStatus::AwaitingApproval;
    instances::save_progress(&db.pool, request.id, "a", &json!({}), waiting)
        .await
        .unwrap()
        .unwrap();
    let mut ids = vec![];
    for approver in [&one, &two] {
        let made = approvals::create(&db.pool, request.id, "ok", None, approver.id, None).await;
        ids.push(made.unwrap().id);
    }
    assert!(
        approvals::can_decide(&db.pool, ids[0], one.id)
            .await
            .unwrap()
    );
    assert!(
        !approvals::can_decide(&db.pool, ids[0], outsider.id)
            .await
            .unwrap()
    );
    let count = approvals::count_pending_for_approver(&db.pool, two.id).await;
    assert_eq!(count.unwrap(), 1);

    let decide = |status| approvals::decide(&db.pool, ids[0], status, Some("ok"), Some(one.id));
    let (a, b) = tokio::join!(
        decide(ApprovalStatus::Approved),
        decide(ApprovalStatus::Rejected)
    );
    assert!(a.unwrap() != b.unwrap(), "exactly one of them counts");
    approvals::supersede_siblings(&db.pool, request.id, "ok", ids[0])
        .await
        .unwrap();
    let other = approvals::get_by_id(&db.pool, ids[1])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other.status, ApprovalStatus::Superseded);
    let count = approvals::count_pending_for_approver(&db.pool, two.id).await;
    assert_eq!(count.unwrap(), 0);
    // Having been asked still lets them see the request.
    let involved = async |id| approvals::is_involved_approver(&db.pool, request.id, id).await;
    assert!(involved(two.id).await.unwrap());
    assert!(!involved(outsider.id).await.unwrap());
    db.finish().await;
}

#[tokio::test]
async fn approvals_expire_unless_a_question_is_open() {
    let Some(db) = Db::setup().await else { return };
    let (asker, approver) = (db.user("asker").await, db.user("approver").await);
    let request = db.request(&asker).await;
    let at = |minutes| Some(Utc::now() + Duration::minutes(minutes));
    for expires in [at(-5), at(5), None] {
        approvals::create(&db.pool, request.id, "ok", None, approver.id, expires)
            .await
            .unwrap();
    }
    assert_eq!(approvals::list_expired(&db.pool).await.unwrap().len(), 1);
    db.sql("UPDATE workflow_instances SET info_requested_at = CURRENT_TIMESTAMP")
        .await;
    assert!(approvals::list_expired(&db.pool).await.unwrap().is_empty());
    db.finish().await;
}

#[tokio::test]
async fn group_members_come_and_go() {
    let Some(db) = Db::setup().await else { return };
    let (one, two) = (db.user("one").await, db.user("two").await);
    let group = approver_groups::ensure(&db.pool, "it", None).await.unwrap();
    let same = approver_groups::ensure(&db.pool, "it", Some("x"))
        .await
        .unwrap();
    assert_eq!(group.id, same.id);
    for user in [&one, &one, &two] {
        approver_groups::add_member(&db.pool, group.id, user.id)
            .await
            .unwrap();
    }
    db.sql("UPDATE users SET is_active = FALSE WHERE display_name = 'two'")
        .await;
    let members = approver_groups::members(&db.pool, group.id).await.unwrap();
    assert_eq!(members, [one.id, two.id]);
    let active = approver_groups::active_members(&db.pool, group.id)
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    approver_groups::remove_member(&db.pool, group.id, one.id)
        .await
        .unwrap();
    let active = approver_groups::active_members(&db.pool, group.id)
        .await
        .unwrap();
    assert!(active.is_empty());
    db.finish().await;
}

#[tokio::test]
async fn department_names_are_unique() {
    let Some(db) = Db::setup().await else { return };
    let new = |name: &str| NewDepartment {
        name: name.into(),
        parent_department_id: None,
    };
    let roads = departments::create(&db.pool, &new("Roads")).await.unwrap();
    assert!(departments::create(&db.pool, &new("Roads")).await.is_err());
    let found = departments::get_by_name(&db.pool, "Roads").await.unwrap();
    assert_eq!(found.unwrap().id, roads.id);
    assert!(
        departments::get_by_name(&db.pool, "Parks")
            .await
            .unwrap()
            .is_none()
    );
    db.finish().await;
}

#[tokio::test]
async fn sign_in_attempts_are_limited_and_forgiven() {
    let Some(db) = Db::setup().await else { return };
    let limit = Limit {
        failures: 3,
        window: Duration::minutes(10),
    };
    let now = Utc::now();
    let attempt = async |at| {
        login_limits::begin(&db.pool, "k", limit, at, |over| {
            Duration::minutes(1 + over as i64)
        })
        .await
        .unwrap()
    };
    let allowed = Attempt::Allowed { blocks_until: None };
    assert_eq!(attempt(now).await, allowed);
    assert_eq!(attempt(now).await, allowed);
    // One turned out to be the right password.
    login_limits::forgive_one(&db.pool, "k", limit)
        .await
        .unwrap();
    assert_eq!(attempt(now).await, allowed);
    assert!(matches!(
        attempt(now).await,
        Attempt::Allowed {
            blocks_until: Some(_)
        }
    ));
    assert!(matches!(attempt(now).await, Attempt::Blocked { .. }));
    let blocked = async |at| {
        login_limits::blocked_until(&db.pool, "k", at)
            .await
            .unwrap()
    };
    assert!(blocked(now).await.is_some());
    assert!(blocked(now + Duration::minutes(2)).await.is_none());
    // Long enough later, counting starts over.
    assert_eq!(attempt(now + Duration::minutes(11)).await, allowed);
    login_limits::clear(&db.pool, "k").await.unwrap();
    assert_eq!(attempt(now).await, allowed);
    db.finish().await;
}

#[tokio::test]
async fn audit_entries_are_found_and_changes_noticed() {
    let Some(db) = Db::setup().await else { return };
    audit_chain::start(&db.pool).await.unwrap();
    for (action, id) in [
        ("a.one", "1"),
        ("a.two", "2"),
        ("a%three", "3"),
        ("b.one", "1"),
    ] {
        let entry = NewAuditLogEntry {
            actor_user_id: None,
            action: action.into(),
            entity_type: "thing".into(),
            entity_id: Some(id.into()),
            metadata_json: Some(json!({ "n": id })),
        };
        audit::record(&db.pool, &entry).await.unwrap();
    }
    let count = async |action: Option<&str>, id: Option<&str>| {
        let filter = AuditFilter {
            action: action.map(Into::into),
            entity_id: id.map(Into::into),
            ..Default::default()
        };
        audit::count(&db.pool, &filter).await.unwrap()
    };
    assert_eq!(count(None, None).await, 4);
    assert_eq!(count(Some("a.*"), None).await, 2);
    assert_eq!(count(Some("a%*"), None).await, 1, "% isn't a wildcard");
    assert_eq!(count(Some("a.one"), None).await, 1);
    assert_eq!(count(None, Some("1")).await, 2);

    let problems = async || {
        let report = audit_chain::verify(&db.pool, None).await.unwrap();
        report.problem_count
    };
    assert_eq!(problems().await, 0);
    db.sql("UPDATE audit_log SET metadata_json = '{\"n\": \"9\"}' WHERE action = 'a.two'")
        .await;
    assert_eq!(problems().await, 1);
    db.finish().await;
}

#[tokio::test]
async fn a_ticket_is_claimed_by_one_worker() {
    let Some(db) = Db::setup().await else { return };
    let asker = db.user("asker").await;
    let request = db.request(&asker).await;
    let payload = json!({ "summary": "x" });
    let queue = |id| {
        let prepared = Ok((TargetSystem::Webhook, None, &payload));
        tickets::queue(&db.pool, id, request.id, "s", &payload, prepared)
    };
    let ticket = Uuid::new_v4();
    assert!(queue(ticket).await.unwrap());
    assert!(!queue(Uuid::new_v4()).await.unwrap(), "already submitted");
    assert_eq!(db.status(request.id).await, InstanceStatus::Submitting);

    let (a, b) = tokio::join!(
        tickets::claim(&db.pool, ticket, 60),
        tickets::claim(&db.pool, ticket, 60)
    );
    assert!(a.unwrap().is_some() != b.unwrap().is_some());
    assert!(tickets::list_due(&db.pool, 9).await.unwrap().is_empty());
    // Its worker died: due again, and flagged as maybe having arrived.
    db.sql("UPDATE tickets SET next_attempt_at = CURRENT_TIMESTAMP")
        .await;
    let again = tickets::claim(&db.pool, ticket, 60).await.unwrap().unwrap();
    assert!(again.maybe_delivered && again.attempts == 2);

    tickets::mark_failed(&db.pool, &again, "no", false)
        .await
        .unwrap();
    assert_eq!(db.status(request.id).await, InstanceStatus::Failed);
    let told = async || {
        tickets::mark_failure_notified(&db.pool, ticket)
            .await
            .unwrap()
    };
    assert!(told().await);
    assert!(!told().await, "admins are told once");
    db.finish().await;
}

#[tokio::test]
async fn retention_rules_are_saved_and_applied() {
    let Some(db) = Db::setup().await else { return };
    let mut rules = RetentionRules::default();
    assert_eq!(retention::rules(&db.pool).await.unwrap(), rules);
    rules.request = Some(24);
    rules.unsubmitted = Some(1);
    retention::set_rules(&db.pool, &rules).await.unwrap();
    assert_eq!(retention::rules(&db.pool).await.unwrap(), rules);

    let asker = db.user("asker").await;
    let request = db.request(&asker).await;
    let ordinary = RetentionClass::Finished(ServiceKind::Request);
    db.sql(
        "UPDATE workflow_instances SET status = 'completed', \
            completed_at = CURRENT_TIMESTAMP - INTERVAL 23 MONTH",
    )
    .await;
    let due = async || retention::count_due(&db.pool, ordinary, 24).await.unwrap();
    assert_eq!(due().await, 0);
    db.sql("UPDATE workflow_instances SET completed_at = completed_at - INTERVAL 2 MONTH")
        .await;
    assert_eq!(due().await, 1);

    // Nothing is lost if it isn't finished.
    let purge = retention::begin(&db.pool, request.id, ordinary, 24).await;
    drop(purge.unwrap().expect("due"));
    assert_eq!(due().await, 1);
    let urgent = RetentionClass::Finished(ServiceKind::Urgent);
    let wrong = retention::begin(&db.pool, request.id, urgent, 24).await;
    assert!(wrong.unwrap().is_none());

    let purge = retention::begin(&db.pool, request.id, ordinary, 24).await;
    purge.unwrap().unwrap().finish().await.unwrap();
    assert_eq!(due().await, 0);
    let held = retention::set_hold(&db.pool, request.id, Some("late")).await;
    assert!(!held.unwrap());
    db.finish().await;
}

#[tokio::test]
async fn emails_and_sign_ins_are_taken_once() {
    let Some(db) = Db::setup().await else { return };
    let asker = db.user("asker").await;
    let request = db.request(&asker).await;
    instances::mark_submitted(&db.pool, request.id, true)
        .await
        .unwrap();
    let take = || request_events::take_emails(&db.pool, 10);
    let (a, b) = tokio::join!(take(), take());
    assert_eq!(a.unwrap().len() + b.unwrap().len(), 1);

    sso_pending::add_handoff(&db.pool, &[7; 32], asker.id, 60)
        .await
        .unwrap();
    let take = || sso_pending::take_handoff(&db.pool, &[7; 32]);
    let (a, b) = tokio::join!(take(), take());
    assert!(a.unwrap().is_some() != b.unwrap().is_some());
    db.finish().await;
}

#[tokio::test]
async fn a_lock_is_let_go_when_its_work_is_cancelled() {
    let Some(db) = Db::setup().await else { return };
    let forever = lock::with(&db.pool, "x", 0, std::future::pending::<()>());
    let cancelled = tokio::time::timeout(std::time::Duration::from_millis(300), forever).await;
    assert!(cancelled.is_err());
    let next = lock::with(&db.pool, "x", 5, async { 1 }).await.unwrap();
    assert_eq!(next, Some(1));
    db.finish().await;
}
