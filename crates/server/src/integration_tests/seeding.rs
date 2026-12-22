use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_db::repositories::{
    approvals, catalog, checklists, instances, users, workflow_definitions,
};
use servcat_model::{
    CatalogItemDetails, EndOutcome, FieldMapping, InputType, NewServiceCatalogItem, NewUser,
    NewWorkflowDefinition, Role, ServiceKind, Step, StepKind, TargetSystem,
    UpdateServiceCatalogItem, WorkflowGraph,
};

use super::{
    harness::TestApp,
    structured_forms::PNG,
    web_flows::{multipart, multipart_type, web},
};
use crate::catalog_seed;

#[tokio::test]
async fn seeding_twice_adds_nothing_the_second_time() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, _) = app.user(Role::Admin).await;

    let first = catalog_seed::run(app.pool(), admin.id).await.unwrap();
    assert_eq!(first.added, catalog_seed::seed_item_count());
    let second = catalog_seed::run(app.pool(), admin.id).await.unwrap();
    assert_eq!((second.added, second.upgraded), (0, 0));
    assert_eq!(second.skipped, catalog_seed::seed_item_count());

    let items = catalog::list(app.pool(), true).await.unwrap();
    let by_slug = |slug: &str| {
        items
            .iter()
            .find(|i| i.slug.as_deref() == Some(slug))
            .unwrap()
    };
    assert_eq!(
        by_slug("report-a-security-incident").kind,
        ServiceKind::Urgent
    );
    let password = by_slug("password-reset");
    assert_eq!(password.kind, ServiceKind::Troubleshooting);
    assert_eq!(password.seed_revision, catalog_seed::SEED_REVISION);
    let checklist = checklists::get_for_service(app.pool(), password.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checklist.items.len(), 5);
    assert_eq!(
        checklist.checklist.version, 1,
        "re-seeding must not bump the version"
    );
    assert_eq!(checklist.bypasses[0].reason_code, "account_compromised");
    assert_eq!(catalog_seed::pending_upgrades(app.pool()).await.unwrap(), 0);

    app.teardown().await;
}

/// What the previous seed revision left behind for one item: a workflow
/// named "<name> (starter catalog)" made of plain Question steps with
/// `keys`, and a catalog item at seed_revision 0.
async fn legacy_item(
    app: &TestApp,
    slug: &str,
    name: &str,
    workflow_name: &str,
    keys: &[&str],
    details: CatalogItemDetails,
    target: Option<(TargetSystem, FieldMapping)>,
) -> servcat_model::ServiceCatalogItem {
    let (admin, _) = app.user(Role::Admin).await;
    let mut steps: Vec<Step> = keys
        .iter()
        .enumerate()
        .map(|(i, key)| Step {
            id: format!("q{}", i + 1),
            label: key.to_string(),
            kind: StepKind::Question {
                field_key: key.to_string(),
                input_type: InputType::Text,
                required: false,
                options: vec![],
                next: if i + 1 < keys.len() {
                    format!("q{}", i + 2)
                } else {
                    "end".into()
                },
            },
        })
        .collect();
    steps.push(Step {
        id: "end".into(),
        label: "Done".into(),
        kind: StepKind::End {
            outcome: EndOutcome::Completed,
        },
    });
    let (target_system, field_mapping) = target.unzip();
    let definition = workflow_definitions::create(
        app.pool(),
        &NewWorkflowDefinition {
            name: workflow_name.into(),
            graph: WorkflowGraph {
                entry_step_id: "q1".into(),
                steps,
            },
            field_mapping,
            target_system,
            connector_id: None,
        },
        admin.id,
    )
    .await
    .unwrap();
    // As the 0025 migration does for what earlier versions seeded.
    if workflow_name.ends_with("(starter catalog)") {
        workflow_definitions::mark_seeded(app.pool(), definition.id)
            .await
            .unwrap();
    }
    workflow_definitions::publish(app.pool(), definition.id, None)
        .await
        .unwrap();
    catalog::create(
        app.pool(),
        &NewServiceCatalogItem {
            slug: Some(slug.into()),
            name: name.into(),
            description: Some("Admin-edited description".into()),
            summary: None,
            details: Some(details),
            approval_label: Some("Manager approval".into()),
            target_value: Some(3),
            target_unit: Some(servcat_model::TargetUnit::BusinessDays),
            category: Some("Accounts & Access".into()),
            kind: ServiceKind::Request,
            icon: None,
            sort_order: 0,
            workflow_definition_id: definition.id,
        },
        admin.id,
    )
    .await
    .unwrap()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn reseeding_upgrades_untouched_items_once_and_leaves_customizations_alone() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, _) = app.user(Role::Admin).await;

    // Untouched since the earlier seed, but wired to a webhook by an admin.
    let new_hire = legacy_item(
        &app,
        "new-employee-account-creation",
        "New Employee Account Creation",
        "New Employee Account Creation (starter catalog)",
        &["employee_name", "start_date", "job_title", "department", "manager_name", "notes"],
        CatalogItemDetails {
            included: strings(&[
                "A new user account and email address",
                "Standard access to company-wide systems",
                "A temporary password for first sign-in",
            ]),
            not_included: strings(&[
                "Access to specialized or restricted systems -- request that separately with \"Application or System Access\"",
                "Physical equipment like a computer or phone -- see the Workstations & Devices or Telephone & Mobile categories",
            ]),
            needed: strings(&[
                "The new employee's full legal name",
                "Their start date",
                "Their job title and department",
                "Their manager's name",
            ]),
            keywords: strings(&["admin keyword"]),
        },
        Some((
            TargetSystem::Webhook,
            FieldMapping(
                [
                    ("summary".to_string(), "New hire: {{ answers.employee_name }}".to_string()),
                    ("note".to_string(), "{{ answers.notes }}".to_string()),
                ]
                .into(),
            ),
        )),
    )
    .await;
    // An admin pointed this one at their own workflow and rewrote its copy.
    let custom = legacy_item(
        &app,
        "employee-account-deactivation",
        "Employee Account Deactivation",
        "Our own offboarding workflow",
        &[
            "employee_name",
            "last_day",
            "forward_email_to",
            "special_instructions",
        ],
        CatalogItemDetails {
            included: strings(&["Our own wording"]),
            ..Default::default()
        },
        None,
    )
    .await;

    let summary = catalog_seed::run(app.pool(), admin.id).await.unwrap();
    assert_eq!(summary.added, catalog_seed::seed_item_count() - 2);
    assert_eq!(summary.upgraded, 1);

    let upgraded = catalog::get_by_id(app.pool(), new_hire.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        upgraded.workflow_definition_id,
        new_hire.workflow_definition_id
    );
    assert_eq!(
        upgraded.description.as_deref(),
        Some("Admin-edited description")
    );
    assert_eq!(upgraded.target_value, Some(3));
    assert_eq!(upgraded.approval_label.as_deref(), Some("Manager approval"));
    let details = upgraded.details();
    assert!(
        details
            .included
            .iter()
            .any(|l| l.contains("opened as its own linked request"))
    );
    // The old graph's manager approval now lives in the item's chain.
    let chain: Vec<String> =
        servcat_db::repositories::approval_chains::service_steps(app.pool(), upgraded.id)
            .await
            .unwrap()
            .iter()
            .map(|s| s.spec().to_string())
            .collect();
    assert_eq!(chain, ["manager"]);
    assert_eq!(details.keywords, strings(&["admin keyword"]));
    let definition = workflow_definitions::get_by_id(app.pool(), upgraded.workflow_definition_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(definition.version, 2);
    assert!(definition.is_published);
    assert!(
        !definition
            .graph
            .steps
            .iter()
            .any(|s| matches!(s.kind, servcat_model::StepKind::WaitForApproval { .. }))
    );
    assert_eq!(definition.target_system, Some(TargetSystem::Webhook));
    assert!(definition.field_mapping.is_some());

    let untouched = catalog::get_by_id(app.pool(), custom.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        untouched.workflow_definition_id,
        custom.workflow_definition_id
    );
    assert_eq!(untouched.details().included, strings(&["Our own wording"]));
    assert_eq!(untouched.seed_revision, catalog_seed::SEED_REVISION);

    // An admin switches a seeded troubleshooting item back to a plain
    // request; re-seeding must respect that.
    let password = catalog::list(app.pool(), true)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.slug.as_deref() == Some("password-reset"))
        .unwrap();
    catalog::update(
        app.pool(),
        password.id,
        &UpdateServiceCatalogItem {
            name: None,
            description: None,
            summary: None,
            details: None,
            approval_label: None,
            target_value: None,
            target_unit: None,
            category: None,
            kind: Some(ServiceKind::Request),
            icon: None,
            sort_order: None,
            is_active: None,
        },
    )
    .await
    .unwrap();
    let again = catalog_seed::run(app.pool(), admin.id).await.unwrap();
    assert_eq!((again.added, again.upgraded), (0, 0));
    let password = catalog::get_by_id(app.pool(), password.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(password.kind, ServiceKind::Request);

    app.teardown().await;
}

/// The acceptance check for the converted New Employee form: everything
/// but names, titles, and the optional note is answered with yes/no,
/// checkboxes, and a date picker (plus the photo), through the no-JS web
/// form, and the dispatched ticket carries every answer by label.
#[tokio::test]
async fn new_employee_form_submits_with_only_names_and_titles_typed() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, _) = app.user(Role::Admin).await;
    let new_hire = legacy_item(
        &app,
        "new-employee-account-creation",
        "New Employee Account Creation",
        "New Employee Account Creation (starter catalog)",
        &[
            "employee_name",
            "start_date",
            "job_title",
            "department",
            "manager_name",
            "notes",
        ],
        CatalogItemDetails::default(),
        Some((
            TargetSystem::Webhook,
            FieldMapping(
                [(
                    "summary".to_string(),
                    "New hire: {{ answers.employee_name }}".to_string(),
                )]
                .into(),
            ),
        )),
    )
    .await;
    catalog_seed::run(app.pool(), admin.id).await.unwrap();

    // The equipment children run their own chains (manager, then the
    // department head), so the requester needs a department with a head.
    let (head, _) = app
        .user_with(&[Role::DepartmentHead], None, None, "Clerk Head")
        .await;
    let clerk = servcat_db::repositories::departments::create(
        app.pool(),
        &servcat_model::NewDepartment {
            name: "County Clerk".into(),
            parent_department_id: None,
        },
    )
    .await
    .unwrap();
    servcat_db::repositories::departments::set_head(
        app.pool(),
        clerk.id,
        Some(head.id),
        None,
        false,
    )
    .await
    .unwrap();
    let (finance, _) = app
        .user_with(&[Role::Approver], None, None, "Fin Ance")
        .await;
    let finance_group =
        servcat_db::repositories::approver_groups::get_by_name(app.pool(), "finance")
            .await
            .unwrap()
            .unwrap();
    servcat_db::repositories::approver_groups::add_member(app.pool(), finance_group.id, finance.id)
        .await
        .unwrap();

    let manager = users::create(
        app.pool(),
        &NewUser {
            email: "manager@example.com".into(),
            display_name: "Manager".into(),
            password: None,
            external_idp_subject: None,
            department_id: None,
            manager_user_id: None,
            roles: vec![Role::Approver],
            role: None,
        },
        None,
    )
    .await
    .unwrap();
    let requester = users::create(
        app.pool(),
        &NewUser {
            email: "hr@example.com".into(),
            display_name: "HR".into(),
            password: None,
            external_idp_subject: None,
            department_id: Some(clerk.id),
            manager_user_id: Some(manager.id),
            roles: vec![],
            role: None,
        },
        None,
    )
    .await
    .unwrap();
    let (token, _) = crate::auth::issue_token_pair(&app.state, &requester)
        .await
        .unwrap();
    let (manager_token, _) = crate::auth::issue_token_pair(&app.state, &manager)
        .await
        .unwrap();

    let page = web(
        &app,
        Method::POST,
        &format!("/catalog/{}/request", new_hire.id),
        &token,
        Some("application/x-www-form-urlencoded"),
        vec![],
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let request_uri = page.location.unwrap();
    let answer_uri = format!("{request_uri}/answer");
    let post = |parts: Vec<(&'static str, &'static str)>, file: bool| {
        let app = &app;
        let token = token.clone();
        let answer_uri = answer_uri.clone();
        async move {
            web(
                app,
                Method::POST,
                &answer_uri,
                &token,
                Some(&multipart_type()),
                multipart(&parts, file.then_some(("id_photo", "new-hire.png", PNG))),
            )
            .await
        }
    };

    let page = post(
        vec![
            ("step_id", "q1"),
            ("employee_name", "Pat Example"),
            ("start_date", "2026-11-02"),
            ("job_title", "Deputy Clerk"),
            ("department", "County Clerk"),
            ("manager_name", "Manager"),
        ],
        false,
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let page = post(
        vec![
            ("step_id", "q2"),
            ("needs_email", "true"),
            ("needs_incode", "false"),
            ("needs_desk_phone", "true"),
            ("provides_mobile_number", "false"),
            ("needs_work_cell", "false"),
            ("computer_laptop", "true"),
        ],
        false,
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let page = post(vec![("step_id", "q3")], true).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let page = post(vec![("step_id", "q4"), ("notes", "")], false).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);

    let id: uuid::Uuid = request_uri
        .trim_start_matches("/requests/")
        .parse()
        .unwrap();
    let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
    assert_eq!(instance.status.as_str(), "awaiting_approval");
    let approval = approvals::list_pending_for_approver(app.pool(), manager.id)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let (status, body) = app
        .request(
            Method::POST,
            &format!("/api/approvals/{}/decide", approval.id),
            &manager_token,
            Some(json!({ "decision": "approve" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(app.submitted(&body).await, "completed");
    let (_, payload) = app
        .dispatched()
        .into_iter()
        .find(|(path, _)| path == "/hook")
        .unwrap();
    assert_eq!(payload["summary"], "New hire: Pat Example");
    let body = payload["description"].as_str().unwrap();
    for line in [
        "- New employee's full legal name: Pat Example",
        "- First day / start date: 2026-11-02",
        "- Email account: Yes",
        "- Incode account: No",
        "- Desk phone: Yes",
        "- Will the employee provide their own mobile phone number?: No",
        "- Computer, desktop: No",
        "- Computer, laptop: Yes",
        "- Door and/or camera access: No",
        "- Photo of the employee for their ID badge: new-hire.png (image/png, 1 KB)",
        "Linked requests (each goes through its own approvals)",
        "- New Telephone Request -- Desk phone: Pending approval",
        "- New Computer Request -- Computer, laptop: Pending approval",
        "Approval trail",
        "- Manager: Approved by Manager on ",
    ] {
        assert!(body.contains(line), "missing {line:?} in:\n{body}");
    }
    assert!(!body.contains("Employee's mobile phone number"), "{body}");
    assert!(
        !body.contains("Telephone & Mobile:"),
        "equipment isn't a bare task any more: {body}"
    );

    // Each piece of equipment is its own request through the department
    // head gate: the manager already approved the parent, so that step is
    // skipped, and the head is now asked.
    let children = instances::list_children(app.pool(), id).await.unwrap();
    assert_eq!(children.len(), 2);
    for child in &children {
        assert_eq!(child.status.as_str(), "awaiting_approval");
        let steps = servcat_db::repositories::approval_chains::instance_steps(app.pool(), child.id)
            .await
            .unwrap();
        assert_eq!(steps[0].status.as_str(), "skipped");
        assert_eq!(steps[0].routed_via.as_deref(), Some("parent_request"));
        assert_eq!(steps[1].label, "Department head");
        assert_eq!(steps[1].status.as_str(), "pending");
    }
    let head_queue = approvals::list_pending_for_approver(app.pool(), head.id)
        .await
        .unwrap();
    assert_eq!(head_queue.len(), 2);

    app.teardown().await;
}

/// Revision 4. An install that loaded the catalog at revision 3 has a
/// "General Information / Question" that never creates a ticket.
#[tokio::test]
async fn general_questions_become_tickets_on_existing_installs_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, _) = app.user(Role::Admin).await;
    let slug = "general-information-question";
    let question = legacy_item(
        &app,
        slug,
        "General Information / Question",
        "General Information / Question (starter catalog)",
        &["your_question", "background"],
        CatalogItemDetails::default(),
        Some((
            TargetSystem::Webhook,
            FieldMapping([("summary".to_string(), "Question".to_string())].into()),
        )),
    )
    .await;
    sqlx::query("UPDATE service_catalog_items SET seed_revision = 3, description = ? WHERE id = ?")
        .bind(
            "Use this if you have a general question or need information and none of the other \
         catalog items quite fit. This doesn't create a ticket for further action -- it's \
         simply logged so we can follow up with an answer.",
        )
        .bind(question.id)
        .execute(app.pool())
        .await
        .unwrap();
    catalog_seed::run(app.pool(), admin.id).await.unwrap();

    // Also at revision 3: an admin decided this one needs no approval.
    let items = catalog::list(app.pool(), true).await.unwrap();
    let computer = items
        .iter()
        .find(|i| i.slug.as_deref() == Some("new-computer-request"))
        .unwrap();
    crate::approval_chain::set_service_steps(app.pool(), None, computer, &[])
        .await
        .unwrap();
    sqlx::query("UPDATE service_catalog_items SET seed_revision = 3 WHERE id = ?")
        .bind(computer.id)
        .execute(app.pool())
        .await
        .unwrap();
    let again = catalog_seed::run(app.pool(), admin.id).await.unwrap();
    assert_eq!(again.upgraded, 0, "{:?}", again.upgraded_names);
    let steps = servcat_db::repositories::approval_chains::service_steps(app.pool(), computer.id)
        .await
        .unwrap();
    assert!(steps.is_empty(), "a removed approval chain stays removed");

    let upgraded = catalog::get_by_id(app.pool(), question.id)
        .await
        .unwrap()
        .unwrap();
    assert!(upgraded.description.unwrap().contains("as a ticket"));

    let (_, token) = app.user(Role::Requester).await;
    let (_, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": question.id })),
        )
        .await;
    let uri = format!(
        "/api/instances/{}/answers",
        instance["id"].as_str().unwrap()
    );
    let mut last = json!(null);
    for (key, value) in [
        ("your_question", "When is payroll?"),
        ("background", "None"),
    ] {
        let body = json!({ "field_key": key, "value": value });
        last = app.request(Method::POST, &uri, &token, Some(body)).await.1;
    }
    assert_eq!(app.submitted(&last).await, "completed");
    assert!(
        app.dispatched()
            .iter()
            .any(|(_, body)| body.to_string().contains("When is payroll?")),
        "{:?}",
        app.dispatched()
    );
    app.teardown().await;
}
