//! Health checks, metrics, and several copies of the server at once.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use servcat_db::repositories::sso_pending;
use servcat_model::{Role, ServiceKind};
use uuid::Uuid;

use super::harness::{Mock, TestApp};
use crate::{connector_registry::ConnectorRegistry, sso::SsoService, state::AppState};

const TOKEN: &str = "a-monitoring-token";

/// Another copy of the server on the same database.
fn copy_of(app: &TestApp) -> AppState {
    AppState {
        connectors: Arc::new(ConnectorRegistry::from_config(&app.state.config.connectors)),
        dispatch_wake: Default::default(),
        metrics: Default::default(),
        audit_watch: Default::default(),
        ..app.state.clone()
    }
}

async fn metrics(app: &TestApp, token: Option<&str>) -> (StatusCode, String) {
    let mut request = Request::builder().uri("/metrics");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let (status, body) = app.send(request.body(Body::empty()).unwrap()).await;
    (status, body.as_str().unwrap_or_default().to_string())
}

#[tokio::test]
async fn readiness_needs_the_database_and_its_migrations() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let ask = async |path: &str| {
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        app.send(request).await
    };
    let (status, body) = ask("/health/ready").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    sqlx::query("DELETE FROM _sqlx_migrations ORDER BY version DESC LIMIT 1")
        .execute(app.pool())
        .await
        .unwrap();
    let (status, body) = ask("/health/ready").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["migrations"], "pending");

    app.pool().close().await;
    let (status, body) = ask("/health/ready").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["database"], "unavailable");
    // Restarting wouldn't help, so the process still counts as healthy.
    assert_eq!(ask("/health").await.0, StatusCode::OK);

    app.teardown().await;
}

#[tokio::test]
async fn metrics_need_their_token_and_count_what_happens() {
    let Some(mut app) = TestApp::setup().await else {
        return;
    };
    assert_eq!(
        metrics(&app, Some(TOKEN)).await.0,
        StatusCode::NOT_FOUND,
        "off without a token"
    );
    app.reconfigure(|config| config.metrics_token = Some(TOKEN.into()));
    assert_eq!(metrics(&app, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(metrics(&app, Some("")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        metrics(&app, Some("nope")).await.0,
        StatusCode::UNAUTHORIZED
    );

    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let order = json!({ "catalog_item_id": item.id });
    let submit = || {
        app.request(
            axum::http::Method::POST,
            "/api/instances",
            &token,
            Some(order.clone()),
        )
    };
    let (_, first) = submit().await;
    app.deliver().await;
    app.set_mock(Mock::Down);
    submit().await;
    app.deliver().await;
    let made_up = format!("/nothing/{}", Uuid::new_v4());
    let uri = format!("/api/instances/{}", first["id"].as_str().unwrap());
    for uri in [&made_up, &uri] {
        app.request(axum::http::Method::GET, uri, &token, None)
            .await;
    }

    let (status, text) = metrics(&app, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    for line in [
        "servcat_ticket_attempts_total{target=\"webhook\",result=\"sent\"} 1",
        "servcat_ticket_attempts_total{target=\"webhook\",result=\"retry\"} 1",
        "servcat_ticket_attempt_duration_seconds_count{target=\"webhook\"} 2",
        "servcat_http_requests_total{method=\"POST\",route=\"/api/instances\",status=\"200\"} 2",
        "servcat_http_requests_total{method=\"GET\",route=\"/api/instances/{id}\",status=\"200\"} 1",
        "servcat_http_requests_total{method=\"GET\",route=\"(none)\",status=\"303\"} 1",
        "servcat_tickets_queued 1",
        "servcat_tickets_failed 0",
        "servcat_approvals_pending 0",
        "servcat_approval_oldest_seconds 0",
        "servcat_requests_open 1",
        "servcat_audit_log_problem 0",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }
    assert!(!text.contains(first["id"].as_str().unwrap()), "{text}");

    app.teardown().await;
}

#[tokio::test]
async fn a_sign_in_can_move_between_copies_but_only_once() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (user, _) = app.user(Role::Requester).await;
    let service = || {
        SsoService::new(crate::config::AzureSsoConfig {
            tenant_id: "t".into(),
            client_id: "c".into(),
            client_secret: "s".into(),
            redirect_uri: "https://servcat.example/api/auth/sso/callback".into(),
            frontend_redirect_url: "https://servcat.example/login/sso/complete".into(),
            login_url: "http://127.0.0.1:9".into(),
            graph_url: "http://127.0.0.1:9".into(),
        })
    };
    let (one, two) = (service(), service());
    let pool = app.pool();

    let code = one.issue_handoff_code(pool, user.id).await.unwrap();
    let found = two.redeem_handoff_code(pool, &code).await.unwrap();
    assert_eq!(found, user.id);
    assert!(one.redeem_handoff_code(pool, &code).await.is_err());

    // Used at the same moment on both, it works on one.
    let code = one.issue_handoff_code(pool, user.id).await.unwrap();
    let (a, b) = tokio::join!(
        one.redeem_handoff_code(pool, &code),
        two.redeem_handoff_code(pool, &code)
    );
    assert!(a.is_ok() != b.is_ok());

    // The database doesn't hold anything that could be used.
    let code = one.issue_handoff_code(pool, user.id).await.unwrap();
    let raw: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sso_pending WHERE id = ?")
        .bind(code.as_bytes())
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(raw, 0);
    sqlx::query("UPDATE sso_pending SET expires_at = CURRENT_TIMESTAMP - INTERVAL 1 SECOND")
        .execute(pool)
        .await
        .unwrap();
    assert!(two.redeem_handoff_code(pool, &code).await.is_err());

    // One kind can't be used as the other.
    sso_pending::add_login(pool, &[1; 32], "verifier", "nonce", 60)
        .await
        .unwrap();
    assert!(
        sso_pending::take_handoff(pool, &[1; 32])
            .await
            .unwrap()
            .is_none()
    );
    let taken = sso_pending::take_login(pool, &[1; 32]).await.unwrap();
    assert_eq!(taken, Some(("verifier".into(), "nonce".into())));

    app.teardown().await;
}

#[tokio::test]
async fn copies_dont_repeat_each_others_work() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let other = copy_of(&app);
    let (_, _admin) = app.user(Role::Admin).await;
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let order = json!({ "catalog_item_id": item.id });
    for _ in 0..6 {
        let uri = "/api/instances";
        app.request(axum::http::Method::POST, uri, &token, Some(order.clone()))
            .await;
    }
    let (a, b) = tokio::join!(
        crate::dispatch::run_once(&app.state),
        crate::dispatch::run_once(&other)
    );
    a.unwrap();
    b.unwrap();
    let sent = app.dispatched();
    let tickets = sent.iter().filter(|(path, _)| path == "/hook").count();
    assert_eq!(tickets, 6, "{sent:?}");

    let (a, b) = tokio::join!(
        crate::request_mail::run_once(&app.state),
        crate::request_mail::run_once(&other)
    );
    a.unwrap();
    b.unwrap();
    let received = app.notified();
    let receipts = received
        .iter()
        .filter(|n| n.contains("Request received"))
        .count();
    assert_eq!(receipts, 6, "{received:?}");

    // A lock is free again once its work is done, and held until then.
    let pool = app.pool();
    let (nested, during) = tokio::join!(
        servcat_db::lock::with(pool, "x", 0, async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            servcat_db::lock::with(&other.pool, "x", 0, async {}).await
        }
    );
    assert_eq!((nested.unwrap(), during.unwrap()), (Some(()), None));
    let after = servcat_db::lock::with(pool, "x", 0, async {}).await;
    assert_eq!(after.unwrap(), Some(()));

    app.teardown().await;
}

#[tokio::test]
async fn a_connection_saved_on_one_copy_is_known_to_the_other() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let other = copy_of(&app);
    let (_, admin) = app.user(Role::Admin).await;
    let body = json!({
        "name": "Second webhook", "target_system": "webhook", "url": "https://127.0.0.1:9/x",
    });
    let uri = "/api/admin/connections";
    let (status, saved) = app
        .request(axum::http::Method::POST, uri, &admin, Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let request = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {admin}"))
        .body(Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(crate::routes::build_router(other), request)
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.contains("Second webhook"), "{text}");

    app.teardown().await;
}
