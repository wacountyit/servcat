//! Approval chains, routing problems and the fallback group, department
//! heads and delegates, self-approval, rejection, and reminders.

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{
    approval_chains, approvals, approver_groups, catalog, departments, instances, org_settings,
    users,
};
use servcat_model::{
    ApprovalStepSpec, ApproverResolution, Department, EndOutcome, FieldMapping, InputType,
    NewDepartment, Role, RoutingSettings, ServiceCatalogItem, ServiceKind, Step, StepKind,
    TargetSystem, UpdateUser, User,
};
use uuid::Uuid;

use super::harness::TestApp;

/// County (head: Director) > Ops (head: Head, who reports to Director).
/// Requester reports to Manager, who reports to Head. Fin is in finance.
pub struct Org {
    pub ops: Department,
    pub director: (User, String),
    pub head: (User, String),
    pub manager: (User, String),
    pub requester: (User, String),
    pub finance: (User, String),
    pub admin: (User, String),
}

pub async fn org(app: &TestApp) -> Org {
    let dept = |name: &str, parent: Option<Uuid>| {
        let name = name.to_string();
        async move {
            departments::create(
                app.pool(),
                &NewDepartment {
                    name,
                    parent_department_id: parent,
                },
            )
            .await
            .unwrap()
        }
    };
    let county = dept("County", None).await;
    let ops = dept("Ops", Some(county.id)).await;
    let director = app
        .user_with(
            &[Role::DepartmentHead],
            Some(county.id),
            None,
            "Dee Director",
        )
        .await;
    let head = app
        .user_with(
            &[Role::DepartmentHead],
            Some(ops.id),
            Some(director.0.id),
            "Hal Head",
        )
        .await;
    let manager = app
        .user_with(
            &[Role::Approver],
            Some(ops.id),
            Some(head.0.id),
            "Mo Manager",
        )
        .await;
    let requester = app
        .user_with(&[], Some(ops.id), Some(manager.0.id), "Rae Requester")
        .await;
    let finance = app
        .user_with(&[Role::Approver], None, None, "Fin Ance")
        .await;
    let admin = app.user_with(&[Role::Admin], None, None, "Ada Admin").await;
    departments::set_head(app.pool(), county.id, Some(director.0.id), None, false)
        .await
        .unwrap();
    departments::set_head(app.pool(), ops.id, Some(head.0.id), None, false)
        .await
        .unwrap();
    let group = approver_groups::get_by_name(app.pool(), "finance")
        .await
        .unwrap()
        .unwrap();
    approver_groups::add_member(app.pool(), group.id, finance.0.id)
        .await
        .unwrap();
    Org {
        ops: departments::get_by_id(app.pool(), ops.id)
            .await
            .unwrap()
            .unwrap(),
        director,
        head,
        manager,
        requester,
        finance,
        admin,
    }
}

fn question() -> Vec<Step> {
    vec![Step {
        id: "q1".into(),
        label: "What do you need?".into(),
        kind: StepKind::Question {
            field_key: "details".into(),
            input_type: InputType::TextArea,
            required: true,
            options: vec![],
            next: "submit".into(),
        },
    }]
}

pub async fn device_service(app: &TestApp, chain: &[&str]) -> ServiceCatalogItem {
    let item = app
        .item_with_workflow(
            ServiceKind::Request,
            question(),
            Some((
                TargetSystem::Webhook,
                FieldMapping(
                    [(
                        "summary".to_string(),
                        "{{ instance.catalog_item_name }}".to_string(),
                    )]
                    .into(),
                ),
            )),
        )
        .await;
    let specs: Vec<ApprovalStepSpec> = chain
        .iter()
        .map(|s| ApprovalStepSpec::parse(s).unwrap())
        .collect();
    crate::approval_chain::set_service_steps(app.pool(), None, &item, &specs)
        .await
        .unwrap();
    catalog::get_by_id(app.pool(), item.id)
        .await
        .unwrap()
        .unwrap()
}

/// Starts a request and answers its one question; returns the response.
pub async fn submit(
    app: &TestApp,
    item: &ServiceCatalogItem,
    token: &str,
) -> (StatusCode, JsonValue) {
    let (status, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    app.request(
        Method::POST,
        &format!(
            "/api/instances/{}/answers",
            instance["id"].as_str().unwrap()
        ),
        token,
        Some(json!({ "field_key": "details", "value": "A laptop" })),
    )
    .await
}

pub async fn inbox(app: &TestApp, token: &str) -> Vec<JsonValue> {
    let (status, body) = app
        .request(Method::GET, "/api/approvals", token, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    body.as_array().unwrap().clone()
}

pub async fn decide(
    app: &TestApp,
    approval_id: &str,
    token: &str,
    decision: &str,
    comment: Option<&str>,
) -> (StatusCode, JsonValue) {
    app.request(
        Method::POST,
        &format!("/api/approvals/{approval_id}/decide"),
        token,
        Some(json!({ "decision": decision, "comment": comment })),
    )
    .await
}

fn hooks(app: &TestApp) -> Vec<JsonValue> {
    app.dispatched()
        .into_iter()
        .filter(|(p, _)| p == "/hook")
        .map(|(_, b)| b)
        .collect()
}

#[tokio::test]
async fn device_request_goes_manager_then_head_then_finance_before_any_ticket() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager", "department_head", "finance"]).await;
    assert_eq!(
        item.approval_label.as_deref(),
        Some("Manager, then department head, then finance approval")
    );

    let (status, instance) = submit(&app, &item, &o.requester.1).await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    assert_eq!(instance["status"], "awaiting_approval");
    let id = instance["id"].as_str().unwrap().to_string();
    assert!(hooks(&app).is_empty(), "no ticket before approvals");

    // Only the manager is asked first.
    assert!(inbox(&app, &o.head.1).await.is_empty());
    let pending = inbox(&app, &o.manager.1).await;
    assert_eq!(pending.len(), 1);
    assert!(
        app.notified()
            .contains(&format!("approval:{}", o.manager.0.email))
    );
    let (status, _) = decide(
        &app,
        pending[0]["id"].as_str().unwrap(),
        &o.manager.1,
        "approve",
        Some("OK by me"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(hooks(&app).is_empty());

    // The requester sees which step it's waiting on.
    let page = super::web_flows::web(
        &app,
        Method::GET,
        &format!("/requests/{id}"),
        &o.requester.1,
        None,
        vec![],
    )
    .await;
    assert!(
        page.body
            .contains("Pending approval: Department head (Hal Head)"),
        "{}",
        page.body
    );

    let pending = inbox(&app, &o.head.1).await;
    assert_eq!(pending.len(), 1);
    decide(
        &app,
        pending[0]["id"].as_str().unwrap(),
        &o.head.1,
        "approve",
        None,
    )
    .await;
    assert!(hooks(&app).is_empty());

    let pending = inbox(&app, &o.finance.1).await;
    assert_eq!(pending.len(), 1);
    let (status, done) = decide(
        &app,
        pending[0]["id"].as_str().unwrap(),
        &o.finance.1,
        "approve",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(app.submitted(&done).await, "completed");

    let sent = hooks(&app);
    assert_eq!(sent.len(), 1);
    let body = sent[0]["description"].as_str().unwrap();
    assert!(body.contains("Approval trail"), "{body}");
    assert!(
        body.contains("- Manager: Approved by Mo Manager on "),
        "{body}"
    );
    assert!(body.contains("-- \"OK by me\""), "{body}");
    assert!(
        body.contains("- Department head: Approved by Hal Head on "),
        "{body}"
    );
    assert!(
        body.contains("- Finance: Approved by Fin Ance on "),
        "{body}"
    );

    app.teardown().await;
}

#[tokio::test]
async fn same_person_on_two_steps_approves_once() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    // The manager reports straight to the head: for the manager's own
    // request, manager and department head are the same person.
    let item = device_service(&app, &["manager", "department_head"]).await;
    let (_, instance) = submit(&app, &item, &o.manager.1).await;
    let steps = approval_chains::instance_steps(
        app.pool(),
        instance["id"].as_str().unwrap().parse().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(steps[1].status.as_str(), "skipped");
    assert_eq!(steps[1].routed_via.as_deref(), Some("same_approver"));
    let pending = inbox(&app, &o.head.1).await;
    let (_, done) = decide(
        &app,
        pending[0]["id"].as_str().unwrap(),
        &o.head.1,
        "approve",
        None,
    )
    .await;
    assert_eq!(app.submitted(&done).await, "completed");
    app.teardown().await;
}

#[tokio::test]
async fn a_head_requesting_their_own_device_escalates_never_self_approves() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["department_head"]).await;

    // Ops head -> County's head.
    let (status, instance) = submit(&app, &item, &o.head.1).await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    assert!(
        inbox(&app, &o.head.1).await.is_empty(),
        "never your own approval"
    );
    let pending = inbox(&app, &o.director.1).await;
    assert_eq!(pending.len(), 1);
    let steps = approval_chains::instance_steps(
        app.pool(),
        instance["id"].as_str().unwrap().parse().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(steps[0].routed_via.as_deref(), Some("parent_department"));

    // County's head has no parent: no fallback means a specific 409...
    let (status, body) = submit(&app, &item, &o.director.1).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "requester_is_department_head");
    assert!(
        body.get("detail").is_none(),
        "requesters don't see the admin detail"
    );

    // ...and with a fallback group, the fallback group decides.
    let fallback = approver_groups::ensure(app.pool(), "it_approvers", None)
        .await
        .unwrap();
    approver_groups::add_member(app.pool(), fallback.id, o.finance.0.id)
        .await
        .unwrap();
    set_fallback(&app, Some(fallback.id)).await;
    let (status, body) = submit(&app, &item, &o.director.1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(inbox(&app, &o.finance.1).await.len(), 1);

    app.teardown().await;
}

async fn set_fallback(app: &TestApp, group: Option<Uuid>) {
    let current = org_settings::get(app.pool()).await.unwrap();
    org_settings::update_routing(
        app.pool(),
        &RoutingSettings {
            fallback_approver_group_id: group,
            support_contact: Some("the IT desk at x1234".into()),
            head_self_escalation: current.head_self_escalation,
            approval_reminder_days: current.approval_reminder_days,
            escalate_to_delegate: current.escalate_to_delegate,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn nobody_can_approve_their_own_request() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    // An admin who is in the finance group and requests something finance
    // approves: the step goes to the other members, never the requester.
    let (admin, admin_token) = (o.admin.0.clone(), o.admin.1.clone());
    users::update(
        app.pool(),
        admin.id,
        &UpdateUser {
            department_id: Some(o.ops.id),
            manager_user_id: Some(o.manager.0.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let group = approver_groups::get_by_name(app.pool(), "finance")
        .await
        .unwrap()
        .unwrap();
    approver_groups::add_member(app.pool(), group.id, admin.id)
        .await
        .unwrap();
    let item = device_service(&app, &["finance"]).await;
    let (_, instance) = submit(&app, &item, &admin_token).await;
    let instance_id: Uuid = instance["id"].as_str().unwrap().parse().unwrap();
    let rows = approvals::list_for_instance(app.pool(), instance_id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].approver_user_id, o.finance.0.id);

    // Even holding the approval id, the requester can't decide it.
    let (status, body) = decide(&app, &rows[0].id.to_string(), &admin_token, "approve", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "nobody can approve their own request");

    // A requester listed as their own manager is a routing problem.
    users::update(
        app.pool(),
        o.requester.0.id,
        &UpdateUser {
            manager_user_id: Some(o.requester.0.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let manager_item = device_service(&app, &["manager"]).await;
    let (status, body) = submit(&app, &manager_item, &o.requester.1).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "manager_is_requester");

    app.teardown().await;
}

#[tokio::test]
async fn rejection_needs_a_reason_ends_the_request_and_tells_the_requester() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager", "department_head"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let id: Uuid = instance["id"].as_str().unwrap().parse().unwrap();
    let pending = inbox(&app, &o.manager.1).await;
    let approval_id = pending[0]["id"].as_str().unwrap().to_string();

    let (status, body) = decide(&app, &approval_id, &o.manager.1, "reject", Some("   ")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["field_errors"]["comment"].is_string());

    let (status, body) = decide(
        &app,
        &approval_id,
        &o.manager.1,
        "reject",
        Some("Over budget this year"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "rejected");
    let steps = approval_chains::instance_steps(app.pool(), id)
        .await
        .unwrap();
    assert_eq!(steps[0].status.as_str(), "rejected");
    assert_eq!(steps[0].comment.as_deref(), Some("Over budget this year"));
    assert_eq!(steps[1].status.as_str(), "skipped");
    assert!(
        inbox(&app, &o.head.1).await.is_empty(),
        "later steps are never asked"
    );
    assert!(hooks(&app).is_empty(), "nothing reaches IT");
    assert!(
        app.notified().contains(&format!(
            "rejected:{}:Over budget this year",
            o.requester.0.email
        )),
        "{:?}",
        app.notified()
    );

    // The same rule from the web UI: a reasonless reject re-renders with an error.
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let _ = instance;
    let pending = inbox(&app, &o.manager.1).await;
    let page = super::web_flows::web(
        &app,
        Method::POST,
        &format!("/approvals/{}/decide", pending[0]["id"].as_str().unwrap()),
        &o.manager.1,
        Some("application/x-www-form-urlencoded"),
        b"decision=reject&comment=".to_vec(),
    )
    .await;
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        page.body
            .contains("Please give a reason for rejecting this request.")
    );

    app.teardown().await;
}

/// Every condition that used to collapse into one generic 409 now has its
/// own reason (detail shown only to staff), and the fallback group takes
/// the request instead when one is configured.
#[tokio::test]
async fn each_routing_problem_is_specific_and_the_fallback_catches_it() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let manager_item = device_service(&app, &["manager"]).await;
    let head_item = device_service(&app, &["department_head"]).await;
    approver_groups::ensure(app.pool(), "facilities_temp", None)
        .await
        .unwrap();
    let group_item = device_service(&app, &["group:facilities_temp"]).await;

    struct Case {
        code: &'static str,
    }
    let check = |status: StatusCode, body: &JsonValue, case: &Case| {
        assert_eq!(status, StatusCode::CONFLICT, "{}: {body}", case.code);
        assert_eq!(body["reason"], case.code, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("the IT desk at x1234"),
            "{body}"
        );
        assert!(body.get("detail").is_none(), "{body}");
    };
    set_fallback(&app, None).await;

    // No manager.
    let (_lonely, lonely_token) = app.user_with(&[], Some(o.ops.id), None, "No Manager").await;
    let (status, body) = submit(&app, &manager_item, &lonely_token).await;
    check(
        status,
        &body,
        &Case {
            code: "requester_has_no_manager",
        },
    );

    // Manager deactivated.
    let (gone, _) = app.user_with(&[], None, None, "Gone Manager").await;
    let (orphan, orphan_token) = app
        .user_with(&[], Some(o.ops.id), Some(gone.id), "Orphan")
        .await;
    users::deactivate(app.pool(), gone.id).await.unwrap();
    let (status, body) = submit(&app, &manager_item, &orphan_token).await;
    check(
        status,
        &body,
        &Case {
            code: "manager_inactive",
        },
    );

    // No department.
    let (_, nodept_token) = app
        .user_with(&[], None, Some(o.manager.0.id), "No Dept")
        .await;
    let (status, body) = submit(&app, &head_item, &nodept_token).await;
    check(
        status,
        &body,
        &Case {
            code: "requester_has_no_department",
        },
    );

    // Department without a head.
    let headless = departments::create(
        app.pool(),
        &NewDepartment {
            name: "Headless".into(),
            parent_department_id: None,
        },
    )
    .await
    .unwrap();
    let (_, headless_token) = app
        .user_with(
            &[],
            Some(headless.id),
            Some(o.manager.0.id),
            "Headless Member",
        )
        .await;
    let (status, body) = submit(&app, &head_item, &headless_token).await;
    check(
        status,
        &body,
        &Case {
            code: "department_has_no_head",
        },
    );

    // Head deactivated.
    let (temp_head, _) = app
        .user_with(&[Role::DepartmentHead], None, None, "Temp Head")
        .await;
    departments::set_head(app.pool(), headless.id, Some(temp_head.id), None, false)
        .await
        .unwrap();
    users::deactivate(app.pool(), temp_head.id).await.unwrap();
    let (status, body) = submit(&app, &head_item, &headless_token).await;
    check(
        status,
        &body,
        &Case {
            code: "department_head_inactive",
        },
    );

    // Group with no eligible members, and a group that's since been deleted.
    let (status, body) = submit(&app, &group_item, &o.requester.1).await;
    check(
        status,
        &body,
        &Case {
            code: "approver_group_empty",
        },
    );
    let temp = approver_groups::get_by_name(app.pool(), "facilities_temp")
        .await
        .unwrap()
        .unwrap();
    approver_groups::delete(app.pool(), temp.id).await.unwrap();
    let (status, body) = submit(&app, &group_item, &o.requester.1).await;
    check(
        status,
        &body,
        &Case {
            code: "approver_group_missing",
        },
    );

    // Legacy WaitForApproval steps get the same treatment.
    for (resolution, code) in [
        (
            ApproverResolution::Static { user_id: gone.id },
            "static_approver_unavailable",
        ),
        (
            ApproverResolution::Static {
                user_id: o.requester.0.id,
            },
            "approver_is_requester",
        ),
        (
            ApproverResolution::RoleInDepartment { role: Role::Agent },
            "no_user_with_role_in_department",
        ),
    ] {
        let legacy = legacy_item(&app, resolution).await;
        let (status, body) = submit(&app, &legacy, &o.requester.1).await;
        check(status, &body, &Case { code });
    }

    // Staff see the specific reason too.
    let (_, staff_token) = app
        .user_with(
            &[Role::Agent],
            Some(o.ops.id),
            None,
            "Agent Without Manager",
        )
        .await;
    let (status, body) = submit(&app, &manager_item, &staff_token).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["detail"], "Requester has no manager assigned");

    // The routing report lists exactly these people, by reason.
    let (_, admin_token) = (o.admin.0.clone(), o.admin.1.clone());
    let (status, report) = app
        .request(Method::GET, "/api/admin/routing-issues", &admin_token, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let codes_for = |name: &str| -> Vec<String> {
        report["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["user"]["display_name"] == name)
            .map(|u| {
                u["problems"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p["code"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(codes_for("No Manager"), ["requester_has_no_manager"]);
    assert_eq!(codes_for("Orphan"), ["manager_inactive"]);
    assert_eq!(codes_for("No Dept"), ["requester_has_no_department"]);
    assert!(codes_for("Rae Requester").is_empty());
    assert!(
        report["departments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "Headless")
    );

    // With a fallback group, the same requests route there instead.
    let fallback = approver_groups::ensure(app.pool(), "it_approvers", None)
        .await
        .unwrap();
    approver_groups::add_member(app.pool(), fallback.id, o.finance.0.id)
        .await
        .unwrap();
    set_fallback(&app, Some(fallback.id)).await;
    let (status, body) = submit(&app, &manager_item, &lonely_token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let steps =
        approval_chains::instance_steps(app.pool(), body["id"].as_str().unwrap().parse().unwrap())
            .await
            .unwrap();
    assert_eq!(steps[0].routed_via.as_deref(), Some("fallback"));
    assert!(
        steps[0]
            .routing_note
            .as_deref()
            .unwrap()
            .contains("Requester has no manager assigned")
    );
    assert_eq!(inbox(&app, &o.finance.1).await.len(), 1);
    let _ = orphan;

    app.teardown().await;
}

async fn legacy_item(app: &TestApp, resolution: ApproverResolution) -> ServiceCatalogItem {
    let mut steps = question();
    if let StepKind::Question { next, .. } = &mut steps[0].kind {
        *next = "approve".into();
    }
    steps.push(Step {
        id: "approve".into(),
        label: "Approval".into(),
        kind: StepKind::WaitForApproval {
            approver_resolution: resolution,
            on_approve: "submit".into(),
            on_reject: "rejected".into(),
            timeout_seconds: None,
        },
    });
    steps.push(Step {
        id: "rejected".into(),
        label: "Rejected".into(),
        kind: StepKind::End {
            outcome: EndOutcome::Rejected,
        },
    });
    app.item_with_workflow(ServiceKind::Request, steps, None)
        .await
}

#[tokio::test]
async fn a_delegate_sees_the_heads_queue_only_while_delegation_is_on() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let (delegate, delegate_token) = app
        .user_with(&[], Some(o.ops.id), Some(o.head.0.id), "Del Egate")
        .await;
    departments::set_head(
        app.pool(),
        o.ops.id,
        Some(o.head.0.id),
        Some(delegate.id),
        false,
    )
    .await
    .unwrap();
    let item = device_service(&app, &["department_head"]).await;
    submit(&app, &item, &o.requester.1).await;

    assert!(inbox(&app, &delegate_token).await.is_empty());
    let approval_id = inbox(&app, &o.head.1).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = decide(&app, &approval_id, &delegate_token, "approve", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not while delegation is off");

    departments::set_head(
        app.pool(),
        o.ops.id,
        Some(o.head.0.id),
        Some(delegate.id),
        true,
    )
    .await
    .unwrap();
    assert_eq!(inbox(&app, &delegate_token).await.len(), 1);
    let (status, done) = decide(&app, &approval_id, &delegate_token, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(app.submitted(&done).await, "completed");
    let rows =
        approvals::list_for_instance(app.pool(), done["id"].as_str().unwrap().parse().unwrap())
            .await
            .unwrap();
    assert_eq!(rows[0].decided_by_user_id, Some(delegate.id));

    // A delegate can't approve their own request through the head's queue.
    let (_, own) = submit(&app, &item, &delegate_token).await;
    assert!(inbox(&app, &delegate_token).await.is_empty(), "{own}");

    app.teardown().await;
}

#[tokio::test]
async fn overdue_approvals_get_one_reminder_and_escalate_to_the_delegate() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let (delegate, delegate_token) = app.user_with(&[], Some(o.ops.id), None, "Del Egate").await;
    departments::set_head(
        app.pool(),
        o.ops.id,
        Some(o.head.0.id),
        Some(delegate.id),
        false,
    )
    .await
    .unwrap();
    let item = device_service(&app, &["department_head"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let id: Uuid = instance["id"].as_str().unwrap().parse().unwrap();

    let deps = crate::orchestrator::Deps::from_state(&app.state);
    assert_eq!(
        crate::approval_reminders::run_once(&deps).await.unwrap(),
        0,
        "not overdue yet"
    );
    sqlx::query("UPDATE instance_approval_steps SET activated_at = NOW() - INTERVAL 5 DAY WHERE workflow_instance_id = ?")
        .bind(id)
        .execute(app.pool())
        .await
        .unwrap();
    assert_eq!(crate::approval_reminders::run_once(&deps).await.unwrap(), 1);
    assert_eq!(
        crate::approval_reminders::run_once(&deps).await.unwrap(),
        0,
        "only once"
    );
    let notified = app.notified();
    assert!(
        notified.contains(&format!("reminder:{}", o.head.0.email)),
        "{notified:?}"
    );
    assert!(
        notified.contains(&format!("reminder:{}", delegate.email)),
        "{notified:?}"
    );
    assert_eq!(
        inbox(&app, &delegate_token).await.len(),
        1,
        "escalated to the delegate"
    );

    app.teardown().await;
}

#[tokio::test]
async fn editing_a_chain_never_changes_an_in_flight_request() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let (status, view) = app
        .request(
            Method::PUT,
            &format!("/api/catalog/{}/approval-steps", item.id),
            &o.admin.1,
            Some(json!({ "steps": ["manager", "department_head", "finance"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["label"],
        "Manager, then department head, then finance approval"
    );
    let (status, _) = app
        .request(
            Method::PUT,
            &format!("/api/catalog/{}/approval-steps", item.id),
            &o.admin.1,
            Some(json!({ "steps": ["group:does_not_exist"] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let pending = inbox(&app, &o.manager.1).await;
    let (_, done) = decide(
        &app,
        pending[0]["id"].as_str().unwrap(),
        &o.manager.1,
        "approve",
        None,
    )
    .await;
    assert_eq!(
        app.submitted(&done).await,
        "completed",
        "kept the one-step chain it started with"
    );
    let _ = instance;
    let page = super::web_flows::web(
        &app,
        Method::GET,
        &format!("/catalog/{}", item.id),
        &o.requester.1,
        None,
        vec![],
    )
    .await;
    assert!(
        page.body
            .contains("Manager, then department head, then finance approval")
    );
    app.teardown().await;
}

#[tokio::test]
async fn new_hire_equipment_children_clear_the_department_head_gate_then_dispatch() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    // A minimal parent with one equipment checkbox wired to a child service.
    let child = device_service(&app, &["manager", "department_head"]).await;
    sqlx::query("UPDATE service_catalog_items SET slug = 'test-laptop' WHERE id = ?")
        .bind(child.id)
        .execute(app.pool())
        .await
        .unwrap();
    let parent = app
        .item_with_workflow(
            ServiceKind::Request,
            vec![Step {
                id: "needs".into(),
                label: "Needs".into(),
                kind: StepKind::Group {
                    fields: vec![servcat_model::FormField {
                        child_service: Some("test-laptop".into()),
                        ..super::structured_forms::field(
                            "laptop",
                            "Computer, laptop",
                            InputType::Checkbox,
                        )
                    }],
                    next: "submit".into(),
                },
            }],
            None,
        )
        .await;
    crate::approval_chain::set_service_steps(
        app.pool(),
        None,
        &parent,
        &[ApprovalStepSpec::parse("manager").unwrap()],
    )
    .await
    .unwrap();

    let (_, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &o.requester.1,
            Some(json!({ "catalog_item_id": parent.id })),
        )
        .await;
    let parent_id: Uuid = instance["id"].as_str().unwrap().parse().unwrap();
    app.request(
        Method::POST,
        &format!("/api/instances/{parent_id}/answers"),
        &o.requester.1,
        Some(json!({ "values": { "laptop": true } })),
    )
    .await;
    assert!(
        instances::list_children(app.pool(), parent_id)
            .await
            .unwrap()
            .is_empty(),
        "not before the parent is approved"
    );

    let approval = inbox(&app, &o.manager.1).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    decide(&app, &approval, &o.manager.1, "approve", None).await;
    let children = instances::list_children(app.pool(), parent_id)
        .await
        .unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].status.as_str(), "awaiting_approval");
    // The parent's ticket went out, listing the pending child; the child's
    // hasn't.
    app.deliver().await;
    let sent = hooks(&app);
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]["description"]
            .as_str()
            .unwrap()
            .contains("Computer, laptop: Pending approval")
    );

    let head_queue = inbox(&app, &o.head.1).await;
    assert_eq!(head_queue.len(), 1);
    let (_, done) = decide(
        &app,
        head_queue[0]["id"].as_str().unwrap(),
        &o.head.1,
        "approve",
        None,
    )
    .await;
    assert_eq!(app.submitted(&done).await, "completed");
    let sent = hooks(&app);
    assert_eq!(sent.len(), 2);
    let child_body = sent[1]["description"].as_str().unwrap();
    assert!(
        child_body.contains("Requested for: Rae Requester"),
        "{child_body}"
    );
    assert!(
        child_body.contains("Item: Computer, laptop"),
        "{child_body}"
    );
    assert!(
        child_body.contains(
            "Manager: Skipped (Already approved by the same person on the parent request)"
        ),
        "{child_body}"
    );
    assert!(
        child_body.contains("Department head: Approved by Hal Head"),
        "{child_body}"
    );

    app.teardown().await;
}
