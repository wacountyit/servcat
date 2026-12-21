//! The audit log: every admin change, decision, sign-in and ticket outcome
//! leaves an entry, and entries can be filtered and exported.

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{audit, users};
use servcat_model::{AuditLogEntry, Role, ServiceKind};
use uuid::Uuid;

use super::{
    approval_chains::{decide, device_service, inbox, org, submit},
    harness::{Mock, TestApp},
    web_flows::{form, web},
};

const PASSWORD: &str = "correct horse battery";
const FORM: Option<&str> = Some("application/x-www-form-urlencoded");

async fn entries(app: &TestApp) -> Vec<AuditLogEntry> {
    audit::list(app.pool(), &Default::default(), 0, 1000)
        .await
        .unwrap()
}

async fn latest(app: &TestApp) -> (String, JsonValue) {
    let entry = entries(app).await.remove(0);
    (entry.action, entry.metadata_json.unwrap())
}

#[tokio::test]
async fn every_admin_change_is_recorded_through_the_api_and_the_pages() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, token) = app.user(Role::Admin).await;
    let (other, _) = app.user(Role::DepartmentHead).await;
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let graph = json!({ "entry_step_id": "e", "steps": [
        { "id": "e", "label": "End", "kind": { "type": "end", "outcome": "completed" } }
    ]});

    let mut expected = 0;
    // Calls the API and checks that exactly one entry, `action`, appeared.
    macro_rules! api {
        ($method:ident, $uri:expr, $body:expr, $action:expr) => {{
            let uri: String = $uri.into();
            let (status, body) = app.request(Method::$method, &uri, &token, $body).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            expected += 1;
            assert_eq!(entries(&app).await.len(), expected, "{uri}");
            let (action, metadata) = latest(&app).await;
            assert_eq!(action, $action, "{uri}");
            assert_eq!(entries(&app).await[0].actor_user_id, Some(admin.id));
            (body, metadata)
        }};
    }
    macro_rules! page {
        ($uri:expr, $fields:expr, $action:expr) => {{
            let uri: String = $uri.into();
            let page = web(&app, Method::POST, &uri, &token, FORM, form($fields)).await;
            assert_eq!(page.status, StatusCode::SEE_OTHER, "{uri}: {}", page.body);
            expected += 1;
            assert_eq!(entries(&app).await.len(), expected, "{uri}");
            let (action, metadata) = latest(&app).await;
            assert_eq!(action, $action, "{uri}");
            metadata
        }};
    }

    // Catalog.
    let new_item =
        json!({ "name": "Badge", "workflow_definition_id": item.workflow_definition_id });
    let (created, meta) = api!(POST, "/api/catalog", Some(new_item), "catalog.create");
    assert_eq!(meta["name"], "Badge");
    let uri = format!("/api/catalog/{}", created["id"].as_str().unwrap());
    let (_, meta) = api!(
        PATCH,
        uri.clone(),
        Some(json!({ "name": "Badges", "kind": "urgent" })),
        "catalog.update"
    );
    assert_eq!(
        meta["changes"],
        json!({
            "name": { "from": "Badge", "to": "Badges" },
            "kind": { "from": "request", "to": "urgent" },
        })
    );
    let (_, meta) = api!(POST, format!("{uri}/deactivate"), None, "catalog.update");
    assert_eq!(
        meta["changes"],
        json!({ "is_active": { "from": true, "to": false } })
    );
    let (_, meta) = api!(
        PUT,
        format!("{uri}/approval-steps"),
        Some(json!({ "steps": ["manager"] })),
        "catalog.approval_steps.update"
    );
    assert_eq!(
        meta["changes"]["steps"],
        json!({ "from": [], "to": ["manager"] })
    );
    let page_uri = format!("/admin/catalog/{}", item.id);
    page!(
        format!("{page_uri}/toggle"),
        &[("is_active", "false".into())],
        "catalog.update"
    );
    let meta = page!(
        format!("{page_uri}/checklist/kind"),
        &[("kind", "troubleshooting".into())],
        "catalog.update"
    );
    assert_eq!(meta["changes"]["kind"]["to"], "troubleshooting");

    // Workflows.
    let (created, meta) = api!(
        POST,
        "/api/workflow-definitions",
        Some(json!({ "name": "Flow", "graph": graph, "target_system": "jira" })),
        "workflow_definition.create"
    );
    assert_eq!(meta["name"], "Flow v1");
    let id = created["id"].as_str().unwrap().to_string();
    let uri = format!("/api/workflow-definitions/{id}");
    api!(
        POST,
        format!("{uri}/publish"),
        None,
        "workflow_definition.publish"
    );
    page!(
        format!("/admin/workflows/{id}/unpublish"),
        &[],
        "workflow_definition.unpublish"
    );
    page!(
        "/admin/workflows",
        &[
            ("name", "Flow 2".into()),
            ("target_system", String::new()),
            ("graph_json", graph.to_string()),
            ("field_mapping_json", String::new()),
        ],
        "workflow_definition.create"
    );

    // Departments.
    let (created, _) = api!(
        POST,
        "/api/departments",
        Some(json!({ "name": "Clerk" })),
        "department.create"
    );
    let id = created["id"].as_str().unwrap().to_string();
    let (_, meta) = api!(
        PATCH,
        format!("/api/departments/{id}"),
        Some(json!({ "name": "County Clerk" })),
        "department.update"
    );
    assert_eq!(meta["changes"]["name"]["from"], "Clerk");
    let meta = page!(
        format!("/admin/departments/{id}/head"),
        &[
            ("head_user_id", other.id.to_string()),
            ("delegate_user_id", String::new())
        ],
        "department.head.assign"
    );
    assert_eq!(meta["changes"]["head_user_id"]["to"], json!(other.id));
    let meta = page!(
        format!("/admin/departments/{id}/delete"),
        &[],
        "department.delete"
    );
    assert_eq!(meta["name"], "County Clerk");

    // Settings, and the logo.
    let (_, meta) = api!(
        PATCH,
        "/api/admin/settings",
        Some(json!({ "app_name": "Help Desk" })),
        "settings.update"
    );
    assert_eq!(
        meta["changes"],
        json!({ "app_name": { "from": "ServCat", "to": "Help Desk" } })
    );
    let meta = page!(
        "/admin/settings",
        &[
            ("app_name", "Help Desk".into()),
            ("allow_local_signup", "true".into()),
            ("timezone", "UTC".into()),
        ],
        "settings.update"
    );
    assert_eq!(meta["changes"]["allow_local_signup"]["to"], true);
    let (status, _) = app
        .send(
            Request::post("/api/admin/settings/logo")
                .header("authorization", format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "image/svg+xml")
                .body(Body::from("<svg/>"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    expected += 1;
    let (action, meta) = latest(&app).await;
    assert_eq!(action, "settings.update");
    assert!(meta["changes"]["logo_url"]["to"].is_string(), "{meta}");
    api!(DELETE, "/api/admin/settings/logo", None, "settings.update");
    let (_, meta) = api!(
        PUT,
        "/api/admin/routing-settings",
        Some(json!({ "approval_reminder_days": 9, "escalate_to_delegate": false })),
        "settings.routing.update"
    );
    assert_eq!(meta["changes"]["approval_reminder_days"]["to"], 9);

    // Users.
    let (created, _) = api!(
        POST,
        "/api/users",
        Some(json!({ "email": "n@example.com", "display_name": "Nia New", "password": PASSWORD })),
        "user.create"
    );
    let id = created["id"].as_str().unwrap().to_string();
    let (_, meta) = api!(
        PATCH,
        format!("/api/users/{id}"),
        Some(json!({ "manager_user_id": other.id })),
        "user.update"
    );
    assert_eq!(
        meta["changes"],
        json!({ "manager_user_id": { "from": null, "to": other.id } })
    );
    let meta = page!(
        format!("/admin/users/{id}/deactivate"),
        &[],
        "user.deactivate"
    );
    assert_eq!(meta["name"], "Nia New");

    let log = serde_json::to_string(&entries(&app).await).unwrap();
    assert!(!log.contains(PASSWORD) && !log.contains("$argon2"), "{log}");

    // Saving without changing anything isn't a change.
    let (status, _) = app
        .request(
            Method::PATCH,
            "/api/admin/settings",
            &token,
            Some(json!({ "app_name": "Help Desk" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(entries(&app).await.len(), expected);

    app.teardown().await;
}

async fn log_in(app: &TestApp, email: &str, password: &str) -> StatusCode {
    let mut request = Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::USER_AGENT, "TestBrowser/1.0")
        .header("x-forwarded-for", "203.0.113.9")
        .body(Body::from(form(&[
            ("email", email.into()),
            ("password", password.into()),
        ])))
        .unwrap();
    let peer: std::net::SocketAddr = "[::ffff:172.18.0.3]:5000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    app.send_raw(request).await.status()
}

#[tokio::test]
async fn sign_ins_are_recorded_with_where_they_came_from() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (user, _) = app.user(Role::Requester).await;
    let hash = crate::auth::hash_password(PASSWORD).unwrap();
    users::set_password_hash(app.pool(), user.id, &hash)
        .await
        .unwrap();
    let client = json!({
        "ip": "172.18.0.3",
        "forwarded_for": "203.0.113.9",
        "user_agent": "TestBrowser/1.0",
    });

    log_in(&app, &user.email, PASSWORD).await;
    let entry = entries(&app).await.remove(0);
    assert_eq!(entry.action, "auth.login");
    assert_eq!(entry.actor_user_id, Some(user.id));
    let meta = entry.metadata_json.unwrap();
    assert_eq!(meta["method"], "password");
    assert_eq!(meta["client"], client);

    log_in(&app, &user.email, "not the password").await;
    let entry = entries(&app).await.remove(0);
    assert_eq!(entry.action, "auth.login.failed");
    assert_eq!(entry.actor_user_id, None, "nobody is signed in");
    assert_eq!(entry.entity_id, Some(user.id.to_string()));
    let meta = entry.metadata_json.unwrap();
    assert_eq!(meta["reason"], "wrong_password");
    assert_eq!(meta["client"], client);

    // The API too, for an address with no account.
    let (status, _) = app
        .send(
            Request::post("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "email": "who@example.com", "password": "x" }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (action, meta) = latest(&app).await;
    assert_eq!(action, "auth.login.failed");
    assert_eq!(meta["email"], "who@example.com");
    assert_eq!(meta["reason"], "unknown_email");

    // Someone typed their password into the email box.
    log_in(&app, PASSWORD, "").await;
    let (_, meta) = latest(&app).await;
    assert_eq!(meta["email"], "(not an email address)");

    // SSO, before and after the account is deactivated.
    let sso = |app: &TestApp| {
        let pool = app.pool().clone();
        async move { crate::auth::authenticate_sso(&pool, user.id, &Default::default()).await }
    };
    assert!(sso(&app).await.is_ok());
    assert_eq!(latest(&app).await.1["method"], "sso");
    users::deactivate(app.pool(), user.id).await.unwrap();
    assert!(sso(&app).await.is_err());
    assert_eq!(latest(&app).await.1["reason"], "deactivated");
    log_in(&app, &user.email, PASSWORD).await;
    assert_eq!(latest(&app).await.1["reason"], "deactivated");

    let log = serde_json::to_string(&entries(&app).await).unwrap();
    assert!(!log.contains(PASSWORD) && !log.contains("not the password"));
    app.teardown().await;
}

#[tokio::test]
async fn decisions_and_ticket_outcomes_are_recorded() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager"]).await;
    let approve = async |decision: &str, comment: Option<&str>| {
        let (_, instance) = submit(&app, &item, &o.requester.1).await;
        let pending = inbox(&app, &o.manager.1).await;
        let approval = pending[0]["id"].as_str().unwrap();
        let (status, body) = decide(&app, approval, &o.manager.1, decision, comment).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        instance["id"].as_str().unwrap().to_string()
    };

    let approved = approve("approve", Some("Fine")).await;
    let entry = entries(&app).await.remove(0);
    assert_eq!(entry.action, "approval.approve");
    assert_eq!(entry.actor_user_id, Some(o.manager.0.id));
    assert_eq!(entry.entity_id.as_deref(), Some(approved.as_str()));
    let meta = entry.metadata_json.unwrap();
    assert_eq!(
        (&meta["comment"], &meta["name"]),
        (&json!("Fine"), &json!("Test service"))
    );

    app.deliver().await;
    let (action, meta) = latest(&app).await;
    assert_eq!(action, "ticket.sent");
    assert_eq!(meta["request_id"], approved.as_str());
    assert_eq!(meta["external_id"], "hook-1");

    approve("reject", Some("No budget")).await;
    let (action, meta) = latest(&app).await;
    assert_eq!(action, "approval.reject");
    assert_eq!(meta["comment"], "No budget");

    app.set_mock(Mock::Refuses);
    approve("approve", None).await;
    app.deliver().await;
    let entry = entries(&app).await.remove(0);
    assert_eq!(entry.action, "ticket.failed");
    assert_eq!(entry.actor_user_id, None);
    let meta = entry.metadata_json.unwrap();
    assert!(meta["error"].as_str().unwrap().contains("400"), "{meta}");

    app.teardown().await;
}

#[tokio::test]
async fn entries_can_be_filtered_and_exported() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, token) = app.user(Role::Admin).await;
    let (_, outsider) = app.user(Role::Agent).await;
    let insert = async |action: &str, actor: Option<Uuid>, entity: &str, at: &str, meta: &str| {
        sqlx::query(
            "INSERT INTO audit_log (id, actor_user_id, action, entity_type, entity_id, \
             metadata_json, created_at) VALUES (?, ?, ?, 'thing', ?, ?, ?)",
        )
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind(action)
        .bind(entity)
        .bind(meta)
        .bind(at)
        .execute(app.pool())
        .await
        .unwrap();
    };
    insert("a_b.one", Some(admin.id), "1", "2026-03-01 05:59:59", "{}").await;
    insert("a_b.two", None, "2", "2026-03-01 06:00:00", "{}").await;
    insert("axb.one", None, "2", "2026-03-02 05:59:59", "{}").await;
    insert(
        "a_b.one",
        None,
        "=1+1",
        "2026-03-02 06:00:00",
        r#"{"name": "<b>Say \"hi\"</b>"}"#,
    )
    .await;
    app.request(
        Method::PATCH,
        "/api/admin/settings",
        &token,
        Some(json!({ "timezone": "America/Chicago" })),
    )
    .await;

    let find = async |filters: &str| {
        let uri = format!("/api/audit-log?{filters}");
        let (status, body) = app.request(Method::GET, &uri, &token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let found = body["entries"].as_array().unwrap();
        assert_eq!(body["total"], found.len());
        found
            .iter()
            .map(|e| {
                format!(
                    "{} {}",
                    e["action"].as_str().unwrap(),
                    e["entity_id"].as_str().unwrap_or("-")
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(find("action=a_b.one").await, ["a_b.one =1+1", "a_b.one 1"]);
    assert_eq!(
        find("action=a_b.*").await,
        ["a_b.one =1+1", "a_b.two 2", "a_b.one 1"],
        "'_' is literal, not a wildcard"
    );
    assert_eq!(find("entity_id=2&action=axb.one").await, ["axb.one 2"]);
    assert_eq!(
        find("from=2026-03-01&to=2026-03-01").await,
        ["axb.one 2", "a_b.two 2"],
        "one whole day in Chicago"
    );
    assert_eq!(
        find(&format!("actor={}&entity_type=thing", admin.id)).await,
        ["a_b.one 1"]
    );
    assert_eq!(find("actor=system&action=a_b.two&from=").await.len(), 1);
    for bad in ["actor=bob", "from=soon"] {
        let uri = format!("/api/audit-log?{bad}");
        let (status, _) = app.request(Method::GET, &uri, &token, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // The page keeps the filters in its form and its links.
    let uri = "/admin/audit-log?action=a_b.*&from=2026-03-01&actor=&page=1";
    let page = web(&app, Method::GET, uri, &token, None, vec![]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("2 entries matching"), "{}", page.body);
    assert!(
        page.body.contains(r#"<option value="a_b.*" selected>"#),
        "{}",
        page.body
    );
    assert!(page.body.contains("/admin/audit-log.csv?action="));
    assert!(!page.body.contains("<b>Say"), "stored text is escaped");

    // More than one batch, all of it exported exactly once.
    sqlx::query(
        "INSERT INTO audit_log (id, action, entity_type, entity_id) \
         SELECT UNHEX(MD5(seq)), 'bulk.row', 'thing', seq FROM seq_1_to_2500",
    )
    .execute(app.pool())
    .await
    .unwrap();
    let csv = async |filters: &str| {
        let uri = format!("/admin/audit-log.csv?{filters}");
        web(&app, Method::GET, &uri, &token, None, vec![]).await
    };
    let bulk = csv("action=bulk.row").await;
    assert_eq!(bulk.status, StatusCode::OK);
    let lines: std::collections::HashSet<&str> = bulk.body.lines().collect();
    assert_eq!(bulk.body.lines().count(), 2501);
    assert_eq!(lines.len(), 2501);
    let (action, meta) = latest(&app).await;
    assert_eq!(action, "audit_log.export");
    assert_eq!(meta["filters"], "action=bulk.row");

    let few = csv("action=a_b.one&from=2026-03-02").await.body;
    assert!(
        few.contains(r#""'=1+1","{""name"":""<b>Say \""hi\""</b>""}""#),
        "{few}"
    );

    for uri in ["/admin/audit-log", "/admin/audit-log.csv"] {
        let page = web(&app, Method::GET, uri, &outsider, None, vec![]).await;
        assert_eq!(page.status, StatusCode::FORBIDDEN, "{uri}");
    }
    app.teardown().await;
}
