//! Connections set up from the admin pages.

use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_model::{FieldMapping, Role, ServiceCatalogItem, ServiceKind, TargetSystem};
use uuid::Uuid;

use super::{
    authoring::{call, ok},
    harness::{Answers, Captured, Mock, TestApp, spawn_mock_ticket_systems},
    lifecycle::{get, hook, post, signed, sync, ticket},
};

struct Other {
    url: String,
    captured: Captured,
    mock: Arc<Mutex<Mock>>,
    answers: Answers,
}

/// Another ticketing system, besides the one the environment points at.
async fn other_system() -> Other {
    let captured = Captured::default();
    let mock = Arc::new(Mutex::new(Mock::Up));
    let answers = Answers::default();
    answers.lock().unwrap().insert(
        "/rest/api/3/myself".into(),
        (200, json!({ "displayName": "Bot" })),
    );
    let url = spawn_mock_ticket_systems(captured.clone(), mock.clone(), answers.clone()).await;
    Other {
        url,
        captured,
        mock,
        answers,
    }
}

fn jira(name: &str, url: &str) -> JsonValue {
    json!({
        "name": name, "target_system": "jira", "url": url,
        "account": "me@example.com", "token": "very-secret-token",
        "hook_secret": "sandbox-hook-secret",
    })
}

const CONNECTIONS: &str = "/admin/connections";

async fn add(app: &TestApp, token: &str, form: JsonValue) -> Uuid {
    let saved = ok(app, Method::POST, CONNECTIONS, token, form).await;
    saved["id"].as_str().unwrap().parse().unwrap()
}

async fn sends_to(app: &TestApp, connection: Option<Uuid>) -> ServiceCatalogItem {
    let mapping = FieldMapping([("summary".to_string(), "x".to_string())].into());
    let item = app
        .item_with_workflow(
            ServiceKind::Request,
            vec![],
            Some((TargetSystem::Jira, mapping)),
        )
        .await;
    sqlx::query("UPDATE workflow_definitions SET connector_id = ? WHERE id = ?")
        .bind(connection)
        .bind(item.workflow_definition_id)
        .execute(app.pool())
        .await
        .unwrap();
    item
}

async fn request(app: &TestApp, item: &ServiceCatalogItem, token: &str) -> Uuid {
    let body = json!({ "catalog_item_id": item.id });
    let made = ok(app, Method::POST, "/instances", token, body).await;
    made["id"].as_str().unwrap().parse().unwrap()
}

fn issue(status: &str, category: &str) -> (u16, JsonValue) {
    let issue = json!({ "key": "IT-1", "fields": { "status": {
        "name": status, "statusCategory": { "key": category },
    } } });
    (200, issue)
}

#[tokio::test]
async fn each_workflow_uses_its_own_connection_from_ticket_to_status() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, requester) = app.user(Role::Requester).await;
    let other = other_system().await;
    let sandbox = add(&app, &admin, jira("Sandbox", &other.url)).await;

    let here = request(&app, &sends_to(&app, None).await, &requester).await;
    let there = request(&app, &sends_to(&app, Some(sandbox)).await, &requester).await;
    app.deliver().await;
    assert_eq!(app.dispatched().len(), 1);
    assert_eq!(other.captured.lock().unwrap().len(), 1);
    assert_eq!(ticket(&app, there).await.connector_id, Some(sandbox));

    // Both tickets are called IT-1, and are followed separately.
    let path = "/rest/api/3/issue/IT-1".to_string();
    let done = issue("Finished", "done");
    let working = issue("Working", "indeterminate");
    app.answers.lock().unwrap().insert(path.clone(), working);
    other.answers.lock().unwrap().insert(path, done);
    sync(&app).await;
    let status = async |i| app.instance_status(i).await;
    assert_ne!(status(here).await, status(there).await);

    let body = json!({ "issue": { "key": "IT-1" } }).to_string();
    let to = format!("connections/{sandbox}");
    for (path, secret, want) in [
        ("jira", "sandbox-hook-secret", StatusCode::UNAUTHORIZED),
        (&to, "jira-hook-secret", StatusCode::UNAUTHORIZED),
        (&to, "sandbox-hook-secret", StatusCode::OK),
    ] {
        assert_eq!(hook(&app, path, signed(secret, &body), &body).await, want);
    }
    let unknown = format!("connections/{}", Uuid::new_v4());
    let sent = hook(&app, &unknown, signed("", &body), &body).await;
    assert_eq!(sent, StatusCode::NOT_FOUND);

    // While a workflow sends to it, it stays on; a ticket keeps it for good.
    let path = format!("{CONNECTIONS}/{sandbox}");
    let off = format!("{path}/disable");
    let (code, _) = call(&app, Method::POST, &off, &admin, json!(null)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    sqlx::query("UPDATE workflow_definitions SET connector_id = NULL")
        .execute(app.pool())
        .await
        .unwrap();
    ok(&app, Method::POST, &off, &admin, json!(null)).await;
    let (code, _) = call(&app, Method::DELETE, &path, &admin, json!(null)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    let unused = add(&app, &admin, jira("Unused", &other.url)).await;
    let path = format!("{CONNECTIONS}/{unused}");
    ok(&app, Method::DELETE, &path, &admin, json!(null)).await;
    app.teardown().await;
}

#[tokio::test]
async fn credentials_go_in_and_never_come_out() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let other = other_system().await;
    let form = jira("Sandbox", &other.url);
    let id = add(&app, &admin, form.clone()).await;

    let secrets = ["very-secret-token", "sandbox-hook-secret"];
    let (stored,): (Vec<u8>,) = sqlx::query_as("SELECT config_enc FROM connectors")
        .fetch_one(app.pool())
        .await
        .unwrap();
    let listed = ok(&app, Method::GET, CONNECTIONS, &admin, json!(null)).await;
    let (log,): (String,) = sqlx::query_as(
        "SELECT CAST(GROUP_CONCAT(metadata_json) AS CHAR) FROM audit_log \
         WHERE action LIKE 'connector.%'",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    let shown = [
        String::from_utf8_lossy(&stored).into_owned(),
        listed.to_string(),
        log,
        get(&app, CONNECTIONS, &admin).await.body,
        get(&app, &format!("{CONNECTIONS}/{id}"), &admin).await.body,
    ];
    for secret in secrets {
        assert!(shown.iter().all(|s| !s.contains(secret)));
    }

    // Blank keeps what's saved, but not for another site.
    let path = format!("{CONNECTIONS}/{id}");
    let saved = || {
        let all = app.state.connectors.all();
        let found = all.into_iter().find(|c| c.id == Some(id)).unwrap();
        (found.name, found.settings.token, found.settings.hook_secret)
    };
    let mut change = json!({ "name": "Renamed", "url": other.url, "account": "me@example.com" });
    ok(&app, Method::PUT, &path, &admin, change.clone()).await;
    assert_eq!(
        saved(),
        ("Renamed".into(), secrets[0].into(), secrets[1].into())
    );
    change["url"] = json!(other_system().await.url);
    let (code, why) = call(&app, Method::PUT, &path, &admin, change).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(why.to_string().contains("API token"), "{why}");

    // With another key the settings can't be read, which only breaks this
    // connection.
    let mut config = app.state.config.connectors.clone();
    config.key = "another-key-another-key-another-key".into();
    let moved = crate::connector_registry::ConnectorRegistry::from_config(&config);
    moved.reload(app.pool()).await.unwrap();
    let broken = moved.all().into_iter().find(|c| c.id == Some(id)).unwrap();
    assert!(broken.connector.is_err());
    assert!(moved.for_new(TargetSystem::Jira, None).is_ok());
    let (code, _) = call(&app, Method::POST, CONNECTIONS, &admin, {
        let mut same_name = form;
        same_name["name"] = json!("RENAMED");
        same_name
    })
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    app.teardown().await;
}

#[tokio::test]
async fn the_admin_pages_cannot_reach_into_the_network() {
    let Some(mut app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let refused = async |app: &TestApp, urls: &[&str]| {
        for url in urls {
            let form = json!({ "name": "x", "target_system": "webhook", "url": url });
            let (code, why) = call(app, Method::POST, CONNECTIONS, &admin, form).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{url}: {why}");
        }
    };
    refused(&app, &["https://example.com/", "http://10.0.0.1/"]).await;
    app.reconfigure(|c| c.connectors.allowed_hosts = vec![]);
    refused(
        &app,
        &[
            "http://example.com/",
            "https://127.0.0.1/",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.1.2.3/",
            "https://[::1]/",
            "https://[::ffff:192.168.0.1]/",
            "https://localhost/",
            "https://user:pass@example.com/",
            "file:///etc/passwd",
            "example.com",
        ],
    )
    .await;
    assert!(app.state.connectors.all().iter().all(|c| c.id.is_none()));
    app.teardown().await;
}

/// The pages: added, tried, broken, turned off.
#[tokio::test]
async fn a_connection_is_set_up_and_tried_on_the_pages() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let other = other_system().await;
    let new = get(&app, "/admin/connections/new/jira", &admin).await;
    assert!(new.body.contains("Account email"));
    let mut fields = vec![
        ("name", "Sandbox"),
        ("target_system", "jira"),
        ("url", other.url.as_str()),
        ("account", "me@example.com"),
    ];
    let page = post(&app, CONNECTIONS, &admin, &fields).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.body.contains("still needed: API token"));
    fields.push(("token", "t"));
    let page = post(&app, CONNECTIONS, &admin, &fields).await;
    assert_eq!(page.location.unwrap(), "/admin/connections?done=saved");

    let id = app
        .state
        .connectors
        .all()
        .iter()
        .find_map(|c| c.id)
        .unwrap();
    let healthy = async || {
        let all = ok(&app, Method::GET, CONNECTIONS, &admin, json!(null)).await;
        let all = all.as_array().unwrap().clone();
        let mine = all.iter().find(|c| c["name"] == "Sandbox").unwrap();
        mine["health"]["ok"].clone()
    };
    assert_eq!(healthy().await, true);
    *other.mock.lock().unwrap() = Mock::Down;
    let at = |action: &str| format!("{CONNECTIONS}/{id}/{action}");
    let page = post(&app, &at("check"), &admin, &[]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert_eq!(healthy().await, false);
    assert!(
        get(&app, CONNECTIONS, &admin)
            .await
            .body
            .contains("badge-failed")
    );
    let page = post(&app, "/admin/connections/check/jira", &admin, &[]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);

    let editor = async || get(&app, "/admin/workflows/new", &admin).await.body;
    let option = format!("jira:{id}");
    assert!(editor().await.contains(&option));
    post(&app, &at("disable"), &admin, &[]).await;
    assert!(!editor().await.contains(&option));
    post(&app, &at("delete"), &admin, &[]).await;
    let page = get(&app, &format!("{CONNECTIONS}/{id}"), &admin).await;
    assert_eq!(page.status, StatusCode::NOT_FOUND);
    app.teardown().await;
}
