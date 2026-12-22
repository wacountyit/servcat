//! Multi-role users: permissions are the union of every role held, every
//! protected route checks "has role X" server-side, role changes apply on
//! the next request, and the guards around admins and department heads.

use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_db::repositories::{audit, departments};
use servcat_model::{NewDepartment, Role, ServiceKind};

use super::{harness::TestApp, web_flows::web};

/// Admin-only JSON API routes (method, path template), with a body where
/// one is needed to get past deserialization to the role check.
fn admin_api_routes(id: &str) -> Vec<(Method, String, Option<serde_json::Value>)> {
    let workflow = json!({
        "name": "zz", "revision": 0, "graph": { "entry_step_id": "e", "steps": [] },
    });
    let workflow_path = |rest: &str| format!("/api/workflow-definitions/{id}{rest}");
    vec![
        (Method::GET, "/api/users".into(), None),
        (
            Method::POST,
            "/api/users".into(),
            Some(
                json!({ "email": "x@example.com", "display_name": "X", "password": "a-long-password-1" }),
            ),
        ),
        (Method::PATCH, format!("/api/users/{id}"), Some(json!({}))),
        (Method::POST, format!("/api/users/{id}/deactivate"), None),
        (Method::GET, "/api/audit-log".into(), None),
        (Method::GET, "/api/audit-log/check".into(), None),
        (Method::GET, "/api/admin/routing-issues".into(), None),
        (
            Method::PUT,
            "/api/admin/routing-settings".into(),
            Some(
                json!({ "fallback_approver_group_id": null, "support_contact": null, "approval_reminder_days": 3, "escalate_to_delegate": true }),
            ),
        ),
        (Method::GET, "/api/admin/directory".into(), None),
        (Method::POST, "/api/admin/directory/check".into(), None),
        (Method::POST, "/api/admin/directory/apply".into(), None),
        (Method::POST, "/api/admin/directory/turn-off".into(), None),
        (
            Method::PUT,
            "/api/admin/directory/role-mappings".into(),
            Some(json!([])),
        ),
        (
            Method::PUT,
            "/api/admin/directory/departments".into(),
            Some(json!({ "directory_name": "X", "target": "none" })),
        ),
        (Method::GET, "/api/approver-groups".into(), None),
        (
            Method::POST,
            "/api/approver-groups".into(),
            Some(json!({ "name": "zz" })),
        ),
        (
            Method::PUT,
            format!("/api/catalog/{id}/approval-steps"),
            Some(json!({ "steps": [] })),
        ),
        (
            Method::PUT,
            format!("/api/catalog/{id}/checklist"),
            Some(json!({ "items": [] })),
        ),
        (
            Method::GET,
            format!("/api/catalog/{id}/checklist/report"),
            None,
        ),
        (
            Method::PATCH,
            format!("/api/departments/{id}/head"),
            Some(json!({})),
        ),
        (Method::GET, format!("/api/departments/{id}/members"), None),
        (
            Method::POST,
            "/api/departments".into(),
            Some(json!({ "name": "D" })),
        ),
        (Method::GET, "/api/workflow-definitions".into(), None),
        (
            Method::POST,
            "/api/workflow-definitions".into(),
            Some(workflow.clone()),
        ),
        (
            Method::POST,
            "/api/workflow-definitions/preview".into(),
            Some(workflow.clone()),
        ),
        (
            Method::POST,
            "/api/workflow-definitions/test-ticket".into(),
            Some(workflow.clone()),
        ),
        (Method::GET, workflow_path(""), None),
        (Method::PUT, workflow_path(""), Some(workflow)),
        (Method::DELETE, workflow_path(""), None),
        (Method::POST, workflow_path("/draft"), None),
        (
            Method::POST,
            workflow_path("/copy"),
            Some(json!({ "name": "zzz" })),
        ),
        (
            Method::GET,
            workflow_path(&format!("/diff?from={id}")),
            None,
        ),
        (Method::POST, workflow_path("/publish"), None),
        (Method::POST, workflow_path("/unpublish"), None),
        (Method::GET, format!("/api/catalog/{id}/visibility"), None),
        (
            Method::PUT,
            format!("/api/catalog/{id}/visibility"),
            Some(json!(null)),
        ),
        (Method::GET, "/api/admin/connections".into(), None),
        (
            Method::POST,
            "/api/admin/connections".into(),
            Some(json!({ "name": "" })),
        ),
        (
            Method::PUT,
            format!("/api/admin/connections/{id}"),
            Some(json!({ "name": "" })),
        ),
        (Method::DELETE, format!("/api/admin/connections/{id}"), None),
        (
            Method::POST,
            format!("/api/admin/connections/{id}/check"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/connections/{id}/enable"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/connections/{id}/disable"),
            None,
        ),
        (Method::PATCH, "/api/admin/settings".into(), Some(json!({}))),
    ]
}

const ADMIN_PAGES: &[&str] = &[
    "/admin/users",
    "/admin/departments",
    "/admin/routing",
    "/admin/directory",
    "/admin/catalog",
    "/admin/workflows",
    "/admin/workflows/new",
    "/admin/connections",
    "/admin/connections/new/jira",
    "/admin/settings",
    "/admin/audit-log",
    "/admin/audit-log/check",
];

#[tokio::test]
async fn every_admin_route_checks_for_the_admin_role_in_the_users_role_set() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let id = item.id.to_string();

    let (_, requester) = app.user(Role::Requester).await;
    let (_, approver_agent_head) = app
        .user_with(
            &[Role::Approver, Role::Agent, Role::DepartmentHead],
            None,
            None,
            "Many Roles",
        )
        .await;
    let (_, admin_and_approver) = app
        .user_with(&[Role::Approver, Role::Admin], None, None, "Admin Too")
        .await;

    for (method, path, body) in admin_api_routes(&id) {
        for (who, token) in [
            ("requester", &requester),
            ("approver+agent+head", &approver_agent_head),
        ] {
            let (status, _) = app
                .request(method.clone(), &path, token, body.clone())
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who} on {method} {path}");
        }
        let (status, resp) = app
            .request(method.clone(), &path, &admin_and_approver, body.clone())
            .await;
        assert_ne!(
            status,
            StatusCode::FORBIDDEN,
            "admin+approver on {method} {path}: {resp}"
        );
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    for page in ADMIN_PAGES {
        assert_eq!(
            web(&app, Method::GET, page, &requester, None, vec![])
                .await
                .status,
            StatusCode::FORBIDDEN,
            "{page}"
        );
        assert_eq!(
            web(&app, Method::GET, page, &approver_agent_head, None, vec![])
                .await
                .status,
            StatusCode::FORBIDDEN,
            "{page}"
        );
        let page_resp = web(&app, Method::GET, page, &admin_and_approver, None, vec![]).await;
        assert_eq!(
            page_resp.status,
            StatusCode::OK,
            "{page}: {}",
            page_resp.body
        );
    }
    app.teardown().await;
}

#[tokio::test]
async fn staff_routes_accept_any_staff_role_alongside_others() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let (_, owner) = app.user(Role::Requester).await;
    let (_, other) = app.user(Role::Requester).await;
    let (_, head_and_agent) = app
        .user_with(
            &[Role::DepartmentHead, Role::Agent],
            None,
            None,
            "Head Agent",
        )
        .await;
    let (_, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &owner,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    let path = format!("/api/instances/{}", instance["id"].as_str().unwrap());
    assert_eq!(
        app.request(Method::GET, &path, &other, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.request(Method::GET, &path, &head_and_agent, None)
            .await
            .0,
        StatusCode::OK
    );
    // `include_inactive` is a staff-only view of the catalog.
    let (_, listed) = app
        .request(
            Method::GET,
            "/api/catalog?include_inactive=true",
            &head_and_agent,
            None,
        )
        .await;
    assert!(listed.as_array().is_some());
    app.teardown().await;
}

#[tokio::test]
async fn a_role_change_applies_to_the_very_next_request_and_is_audited() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, admin_token) = app.user(Role::Admin).await;
    let (user, token) = app.user(Role::Requester).await;
    assert_eq!(
        app.request(Method::GET, "/api/users", &token, None).await.0,
        StatusCode::FORBIDDEN
    );

    let (status, profile) = app
        .request(
            Method::PATCH,
            &format!("/api/users/{}", user.id),
            &admin_token,
            Some(json!({ "roles": ["approver", "admin"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    assert_eq!(profile["roles"], json!(["approver", "admin"]));
    assert_eq!(profile["role"], "admin");
    // Same token, no re-login.
    assert_eq!(
        app.request(Method::GET, "/api/users", &token, None).await.0,
        StatusCode::OK
    );

    let actions: Vec<(String, serde_json::Value)> =
        audit::list(app.pool(), &Default::default(), 0, 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.entity_id.as_deref() == Some(&user.id.to_string()))
            .map(|e| {
                (
                    e.action,
                    json!({ "role": e.metadata_json.unwrap_or_default()["role"] }),
                )
            })
            .collect();
    assert!(actions.contains(&("user.role.grant".into(), json!({ "role": "admin" }))));
    assert!(actions.contains(&("user.role.grant".into(), json!({ "role": "approver" }))));

    // Legacy single-role API clients still work: `role` replaces the set.
    let (_, profile) = app
        .request(
            Method::PATCH,
            &format!("/api/users/{}", user.id),
            &admin_token,
            Some(json!({ "role": "agent" })),
        )
        .await;
    assert_eq!(profile["roles"], json!(["agent"]));
    assert_eq!(
        app.request(Method::GET, "/api/users", &token, None).await.0,
        StatusCode::FORBIDDEN
    );
    let _ = admin;
    app.teardown().await;
}

#[tokio::test]
async fn the_last_admin_and_a_sitting_head_are_protected() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, admin_token) = app.user(Role::Admin).await;

    // The only admin can't lose the role, or be deactivated.
    let (status, body) = app
        .request(
            Method::PATCH,
            &format!("/api/users/{}", admin.id),
            &admin_token,
            Some(json!({ "roles": ["approver"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (second, _) = app.user(Role::Admin).await;
    let (status, _) = app
        .request(
            Method::PATCH,
            &format!("/api/users/{}", admin.id),
            &admin_token,
            Some(json!({ "roles": ["approver"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "fine once there's another admin");
    let (status, _) = app
        .request(
            Method::POST,
            &format!("/api/users/{}/deactivate", second.id),
            &admin_token,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "admin was demoted, so no longer allowed"
    );

    // A head must hold the role, and keeps it while they head a department.
    let (_, root_token) = app.user(Role::Admin).await;
    let dept = departments::create(
        app.pool(),
        &NewDepartment {
            name: "Parks".into(),
            parent_department_id: None,
        },
    )
    .await
    .unwrap();
    let (plain, _) = app.user(Role::Approver).await;
    let (status, body) = app
        .request(
            Method::PATCH,
            &format!("/api/departments/{}/head", dept.id),
            &root_token,
            Some(json!({ "head_user_id": plain.id })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Department head role")
    );

    let (head, _) = app.user(Role::DepartmentHead).await;
    let (status, _) = app
        .request(
            Method::PATCH,
            &format!("/api/departments/{}/head", dept.id),
            &root_token,
            Some(json!({ "head_user_id": head.id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = app
        .request(
            Method::PATCH,
            &format!("/api/users/{}", head.id),
            &root_token,
            Some(json!({ "roles": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("\"Parks\""));

    // Delegation needs a delegate, who isn't the head.
    let (status, _) = app
        .request(
            Method::PATCH,
            &format!("/api/departments/{}/head", dept.id),
            &root_token,
            Some(json!({ "head_user_id": head.id, "delegation_active": true })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = app
        .request(
            Method::PATCH,
            &format!("/api/departments/{}/head", dept.id),
            &root_token,
            Some(json!({ "head_user_id": head.id, "delegate_user_id": head.id })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The web form for roles applies the same guards.
    let page = web(
        &app,
        Method::POST,
        &format!("/admin/users/{}/update", head.id),
        &root_token,
        Some("application/x-www-form-urlencoded"),
        b"roles_submitted=1&is_active=true&department_id=&manager_user_id=".to_vec(),
    )
    .await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(
        page.body.contains("assign a new head there"),
        "{}",
        page.body
    );
    app.teardown().await;
}

/// Users, their roles, and in-flight requests survive 0014-0016 going up,
/// and back down with sqlx's own `undo`, and up again.
#[tokio::test]
async fn existing_users_and_requests_survive_the_role_and_approval_migrations() {
    let Ok(server_url) = std::env::var("TEST_DATABASE_URL") else {
        return;
    };
    let server_url = server_url.trim_end_matches('/').to_string();
    let admin_pool = sqlx::MySqlPool::connect(&server_url).await.unwrap();
    let db = format!("servcat_mig_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {db}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    let pool = sqlx::MySqlPool::connect(&format!("{server_url}/{db}"))
        .await
        .unwrap();

    let migrator = &servcat_db::MIGRATOR;
    let mut conn = pool.acquire().await.unwrap();
    // Up to 0013 by hand (sqlx's own runner only goes all the way up).
    for m in migrator
        .iter()
        .filter(|m| m.version <= 13 && !m.migration_type.is_down_migration())
    {
        sqlx::raw_sql(&m.sql).execute(&mut *conn).await.unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO users (id, email, display_name, role) VALUES \
         (UNHEX(REPLACE(UUID(),'-','')), 'admin@x', 'Admin', 'admin'), \
         (UNHEX(REPLACE(UUID(),'-','')), 'agent@x', 'Agent', 'agent'), \
         (UNHEX(REPLACE(UUID(),'-','')), 'req@x', 'Req', 'requester');",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    // One ticket cut off mid-send, from before 0017's retries.
    sqlx::raw_sql(
        "INSERT INTO workflow_definitions (id, name, definition_json) \
             VALUES (UNHEX(REPEAT('1', 32)), 'wf', '{}'); \
         INSERT INTO service_catalog_items (id, name, workflow_definition_id) \
             VALUES (UNHEX(REPEAT('2', 32)), 'item', UNHEX(REPEAT('1', 32))); \
         INSERT INTO workflow_instances (id, workflow_definition_id, catalog_item_id, \
                 requester_user_id, current_step_id, answers_json) \
             SELECT UNHEX(REPEAT('3', 32)), UNHEX(REPEAT('1', 32)), UNHEX(REPEAT('2', 32)), \
                 id, 'submit', '{}' FROM users WHERE email = 'req@x'; \
         INSERT INTO tickets (id, workflow_instance_id, target_system, rendered_payload_json) \
             VALUES (UNHEX(REPEAT('4', 32)), UNHEX(REPEAT('3', 32)), 'jira', '{}');",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);
    // Mark 0001-0013 as applied so the migrator continues from 0014.
    sqlx::query(
        "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
         installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, success BOOLEAN NOT NULL, \
         checksum BLOB NOT NULL, execution_time BIGINT NOT NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for m in migrator
        .iter()
        .filter(|m| m.version <= 13 && !m.migration_type.is_down_migration())
    {
        sqlx::query("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (?, ?, TRUE, ?, 0)")
            .bind(m.version)
            .bind(&*m.description)
            .bind(&*m.checksum)
            .execute(&pool)
            .await
            .unwrap();
    }

    migrator.run(&pool).await.unwrap();
    let roles_of = |email: &'static str| {
        let pool = pool.clone();
        async move {
            servcat_db::repositories::users::get_by_email(&pool, email)
                .await
                .unwrap()
                .unwrap()
                .roles
        }
    };
    assert!(roles_of("admin@x").await.has(Role::Admin));
    assert!(roles_of("agent@x").await.has(Role::Agent));
    assert!(!roles_of("agent@x").await.has(Role::Admin));
    assert_eq!(roles_of("req@x").await.granted(), &[] as &[Role]);

    let stuck: (String, String, bool) = sqlx::query_as(
        "SELECT t.dispatch_status, i.status, t.maybe_delivered FROM tickets t \
         JOIN workflow_instances i ON i.id = t.workflow_instance_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stuck, ("failed".into(), "failed".into(), true));
    // 0025: a workflow a service already used counts as published.
    let (offered,): (bool,) = sqlx::query_as(
        "SELECT is_published AND published_at IS NOT NULL AND NOT seeded FROM workflow_definitions",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(offered);

    migrator.undo(&pool, 13).await.unwrap();
    let (role,): (String,) = sqlx::query_as("SELECT role FROM users WHERE email = 'agent@x'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(role, "agent");
    migrator.run(&pool).await.unwrap();
    assert!(roles_of("admin@x").await.has(Role::Admin));

    pool.close().await;
    let _ = sqlx::query(&format!("DROP DATABASE {db}"))
        .execute(&admin_pool)
        .await;
}
