//! Who gets asked, and what a decision needs, against a real MariaDB.
//! Skipped (passing) without `TEST_DATABASE_URL`; see TESTING.md.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use servcat_approvals::{
    ApprovalNotifier, ApprovalsError, ApproverTarget, ExpiredApprovalHandler,
    NewApprovalNotification, RoutedVia, RoutingProblem, create_for_instance, decide, resolve,
    resolve_direct, setup_problems, spawn_expiry_poller,
};
use servcat_db::{
    Pool,
    repositories::{
        approvals, approver_groups, audit_chain, catalog, departments, instances, org_settings,
        users, workflow_definitions,
    },
};
use servcat_model::{
    ApprovalDecision, ApprovalStatus, ApproverResolution, Department, InstanceStatus,
    NewDepartment, NewServiceCatalogItem, NewUser, NewWorkflowDefinition, OrgSettings,
    PendingApproval, Role, ServiceKind, User, WorkflowGraph,
};
use uuid::Uuid;

#[derive(Default)]
struct Asked(Mutex<Vec<String>>);

#[async_trait]
impl ApprovalNotifier for Asked {
    async fn notify_new_approval(&self, ctx: &NewApprovalNotification<'_>) {
        let line = format!(
            "{} for {}",
            ctx.approver.display_name, ctx.catalog_item_name
        );
        self.0.lock().unwrap().push(line);
    }
}

struct Db {
    pool: Pool,
    server: Pool,
    name: String,
    settings: OrgSettings,
}

impl Db {
    async fn setup() -> Option<Db> {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("TEST_DATABASE_URL not set; skipping database-backed test");
            return None;
        };
        let url = url.trim_end_matches('/');
        let server = Pool::connect(url).await.unwrap();
        let name = format!("servcat_ap_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&server)
            .await
            .unwrap();
        audit_chain::set_key("approvals-test-audit-key-approvals");
        let pool = servcat_db::connect_and_migrate(&format!("{url}/{name}"))
            .await
            .unwrap();
        org_settings::seed_default(&pool, None, false)
            .await
            .unwrap();
        let settings = org_settings::get(&pool).await.unwrap();
        Some(Db {
            pool,
            server,
            name,
            settings,
        })
    }

    async fn finish(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP DATABASE {}", self.name))
            .execute(&self.server)
            .await
            .unwrap();
    }

    async fn user(&self, name: &str, department: Option<Uuid>, manager: Option<Uuid>) -> User {
        let new = NewUser {
            email: format!("{name}@example.com"),
            display_name: name.into(),
            password: None,
            external_idp_subject: None,
            department_id: department,
            manager_user_id: manager,
            roles: vec![Role::Requester],
            role: None,
        };
        users::create(&self.pool, &new, None).await.unwrap()
    }

    async fn department(&self, name: &str, parent: Option<Uuid>) -> Department {
        let new = NewDepartment {
            name: name.into(),
            parent_department_id: parent,
        };
        departments::create(&self.pool, &new).await.unwrap()
    }

    async fn head(&self, department: &Department, head: &User) {
        sqlx::query("UPDATE departments SET head_user_id = ? WHERE id = ?")
            .bind(head.id)
            .bind(department.id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn leave(&self, user: &User) {
        sqlx::query("UPDATE users SET is_active = FALSE WHERE id = ?")
            .bind(user.id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn group(&self, name: &str, members: &[&User]) -> Uuid {
        let group = approver_groups::ensure(&self.pool, name, None)
            .await
            .unwrap();
        for member in members {
            approver_groups::add_member(&self.pool, group.id, member.id)
                .await
                .unwrap();
        }
        group.id
    }

    async fn problem(&self, requester: &User, target: ApproverTarget) -> RoutingProblem {
        resolve_direct(&self.pool, &self.settings, requester, &target)
            .await
            .unwrap()
            .unwrap_err()
    }

    /// A request waiting for an approval.
    async fn request(&self, requester: &User) -> Uuid {
        let graph = WorkflowGraph {
            entry_step_id: "a".into(),
            steps: vec![],
        };
        let new = NewWorkflowDefinition {
            name: "w".into(),
            graph,
            field_mapping: None,
            target_system: None,
            connector_id: None,
        };
        let definition = workflow_definitions::create(&self.pool, &new, requester.id)
            .await
            .unwrap();
        let new = NewServiceCatalogItem {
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
        };
        let item = catalog::create(&self.pool, &new, requester.id)
            .await
            .unwrap();
        let id = instances::create(&self.pool, definition.id, item.id, requester.id, "a", None)
            .await
            .unwrap()
            .id;
        let answers = serde_json::json!({});
        let status = InstanceStatus::AwaitingApproval;
        instances::save_progress(&self.pool, id, "a", &answers, status)
            .await
            .unwrap()
            .unwrap();
        id
    }
}

#[tokio::test]
async fn each_way_a_manager_cant_be_asked_is_told_apart() {
    let Some(db) = Db::setup().await else { return };
    let boss = db.user("boss", None, None).await;
    let clerk = db.user("clerk", None, Some(boss.id)).await;
    let found = resolve(&db.pool, &db.settings, &clerk, &ApproverTarget::Manager)
        .await
        .unwrap();
    assert_eq!(found.approver_ids, [boss.id]);
    assert_eq!(found.routed_via, RoutedVia::Direct);

    use RoutingProblem as P;
    let manager = ApproverTarget::Manager;
    let problem = db.problem(&boss, manager.clone()).await;
    assert_eq!(problem, P::RequesterHasNoManager);
    let mut own = clerk.clone();
    own.manager_user_id = Some(own.id);
    assert_eq!(
        db.problem(&own, manager.clone()).await,
        P::ManagerIsRequester
    );
    db.leave(&boss).await;
    let problem = db.problem(&clerk, manager).await;
    assert_eq!(problem, P::ManagerInactive("boss".into()));

    let named = |id| ApproverTarget::User(id);
    let problem = db.problem(&clerk, named(boss.id)).await;
    assert_eq!(problem, P::StaticApproverUnavailable);
    let problem = db.problem(&clerk, named(clerk.id)).await;
    assert_eq!(problem, P::ApproverIsRequester);
    db.finish().await;
}

#[tokio::test]
async fn a_heads_own_request_goes_up_a_level() {
    let Some(db) = Db::setup().await else { return };
    let county = db.department("County", None).await;
    let roads = db.department("Roads", Some(county.id)).await;
    let chief = db.user("chief", Some(county.id), None).await;
    let head = db.user("head", Some(roads.id), None).await;
    let clerk = db.user("clerk", Some(roads.id), None).await;
    let target = ApproverTarget::DepartmentHead;

    let problem = db.problem(&clerk, target.clone()).await;
    assert_eq!(problem, RoutingProblem::DepartmentHasNoHead("Roads".into()));
    db.head(&roads, &head).await;
    db.head(&county, &chief).await;
    let route = async |who: &User| resolve(&db.pool, &db.settings, who, &target).await.unwrap();
    let found = route(&clerk).await;
    assert_eq!(
        (found.approver_ids, found.department_id),
        (vec![head.id], Some(roads.id))
    );
    let found = route(&head).await;
    assert_eq!(found.approver_ids, [chief.id]);
    assert_eq!(found.routed_via, RoutedVia::ParentDepartment);
    assert_eq!(found.department_id, Some(county.id));

    // Nobody is above the top.
    let problem = db.problem(&chief, target.clone()).await;
    let top = RoutingProblem::RequesterIsDepartmentHead("County".into());
    assert_eq!(problem, top);
    let problems = setup_problems(&db.pool, &db.settings, &chief)
        .await
        .unwrap();
    assert!(problems.contains(&top), "{problems:?}");
    db.finish().await;
}

#[tokio::test]
async fn what_cant_be_routed_goes_to_the_fallback_group() {
    let Some(mut db) = Db::setup().await else {
        return;
    };
    let clerk = db.user("clerk", None, None).await;
    let helper = db.user("helper", None, None).await;
    let target = ApproverTarget::Manager;
    let refused = resolve(&db.pool, &db.settings, &clerk, &target).await;
    assert!(matches!(
        refused,
        Err(ApprovalsError::Routing(
            RoutingProblem::RequesterHasNoManager
        ))
    ));

    let group = db.group("fallback", &[&clerk]).await;
    db.settings.fallback_approver_group_id = Some(group);
    let refused = resolve(&db.pool, &db.settings, &clerk, &target).await;
    assert!(refused.is_err(), "its only member is the requester");
    db.group("fallback", &[&helper]).await;
    let found = resolve(&db.pool, &db.settings, &clerk, &target)
        .await
        .unwrap();
    assert_eq!(found.approver_ids, [helper.id]);
    assert_eq!(found.routed_via, RoutedVia::Fallback);
    assert!(found.note.unwrap().contains("no manager assigned"));

    let missing = db
        .problem(&clerk, ApproverTarget::Group("nope".into()))
        .await;
    assert_eq!(missing.code(), "approver_group_missing");
    db.finish().await;
}

#[tokio::test]
async fn one_member_decides_for_the_group() {
    let Some(db) = Db::setup().await else { return };
    let clerk = db.user("clerk", None, None).await;
    let (one, two) = (
        db.user("one", None, None).await,
        db.user("two", None, None).await,
    );
    let outsider = db.user("outsider", None, None).await;
    let request = db.request(&clerk).await;
    let asked = Asked::default();
    let mut made = vec![];
    for approver in [&one, &two] {
        let who = ApproverResolution::Static {
            user_id: approver.id,
        };
        made.extend(
            create_for_instance(&db.pool, &asked, request, "ok", &clerk, &who, None)
                .await
                .unwrap(),
        );
    }
    let expected = ["one for Laptop", "two for Laptop"];
    assert_eq!(*asked.0.lock().unwrap(), expected);

    let (first, second) = (made[0].id, made[1].id);
    let try_to = async |id, who: &User, decision, why: Option<&str>| {
        decide(&db.pool, id, who.id, decision, why.map(Into::into)).await
    };
    use ApprovalDecision::{Approve, Reject};
    assert!(matches!(
        try_to(first, &outsider, Approve, None).await,
        Err(ApprovalsError::NotTheApprover { .. })
    ));
    for nothing in [None, Some("  ")] {
        assert!(matches!(
            try_to(first, &one, Reject, nothing).await,
            Err(ApprovalsError::RejectionNeedsReason)
        ));
    }
    let done = try_to(first, &one, Reject, Some(" Too old "))
        .await
        .unwrap();
    assert_eq!(done.status, ApprovalStatus::Rejected);
    assert_eq!(done.comment.as_deref(), Some("Too old"));
    assert!(try_to(second, &two, Approve, None).await.is_err());
    let sibling = approvals::get_by_id(&db.pool, second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sibling.status, ApprovalStatus::Superseded);
    db.finish().await;
}

struct Expired(tokio::sync::mpsc::UnboundedSender<PendingApproval>);

#[async_trait]
impl ExpiredApprovalHandler for Expired {
    async fn handle_expired(&self, approval: PendingApproval) {
        let _ = self.0.send(approval);
    }
}

#[tokio::test]
async fn an_overdue_approval_expires_once_even_with_two_pollers() {
    let Some(db) = Db::setup().await else { return };
    let clerk = db.user("clerk", None, None).await;
    let boss = db.user("boss", None, None).await;
    let request = db.request(&clerk).await;
    let who = ApproverResolution::Static { user_id: boss.id };
    let asked = Asked::default();
    for seconds in [-60, 3600] {
        create_for_instance(&db.pool, &asked, request, "ok", &clerk, &who, Some(seconds))
            .await
            .unwrap();
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let every = std::time::Duration::from_millis(50);
    let pollers =
        [(); 2].map(|_| spawn_expiry_poller(db.pool.clone(), Arc::new(Expired(tx.clone())), every));
    let expired = rx.recv().await.unwrap();
    tokio::time::sleep(every * 6).await;
    assert!(
        rx.try_recv().is_err(),
        "only the overdue one, and only once"
    );
    for poller in pollers {
        poller.abort();
    }
    let now = approvals::get_by_id(&db.pool, expired.id).await.unwrap();
    assert_eq!(now.unwrap().status, ApprovalStatus::Expired);
    db.finish().await;
}
