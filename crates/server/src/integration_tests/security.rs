//! Browser-facing hardening: cookie flags, login redirects, and response
//! headers, as they actually leave the router.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use servcat_db::repositories::users;
use servcat_model::Role;

use super::{harness::TestApp, web_flows::form};

const PASSWORD: &str = "correct horse battery";

async fn login(app: &TestApp, email: &str, password: &str, next: &str) -> Response {
    let body = form(&[
        ("email", email.into()),
        ("password", password.into()),
        ("next", next.into()),
    ]);
    app.send_raw(
        Request::builder()
            .method(Method::POST)
            .uri("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
    )
    .await
}

async fn get(app: &TestApp, uri: &str) -> Response {
    app.send_raw(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
}

fn cookies(res: &Response) -> Vec<&str> {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect()
}

#[tokio::test]
async fn login_sets_secure_cookies_and_stays_on_site() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (user, _) = app.user(Role::Requester).await;
    let hash = crate::auth::hash_password(PASSWORD).unwrap();
    users::set_password_hash(app.pool(), user.id, &hash)
        .await
        .unwrap();

    let res = login(&app, &user.email, PASSWORD, "/requests").await;
    assert_eq!(res.headers()[header::LOCATION], "/requests");
    assert_eq!(cookies(&res).len(), 2);
    for cookie in cookies(&res) {
        assert!(cookie.contains("; Secure"), "{cookie}");
        assert!(cookie.contains("; HttpOnly"), "{cookie}");
    }

    let res = login(&app, &user.email, PASSWORD, "/\\evil.example").await;
    assert_eq!(res.headers()[header::LOCATION], "/");

    let res = login(&app, &user.email, "wrong", "/catalog?a=1&b=2").await;
    assert_eq!(
        res.headers()[header::LOCATION],
        "/login?error=1&next=/catalog?a=1%26b=2"
    );
    assert!(cookies(&res).is_empty());

    app.teardown().await;
}

/// A plain-HTTP deployment has to keep working: a browser would discard a
/// `Secure` cookie there.
#[tokio::test]
async fn cookies_are_not_secure_when_configured_off() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let mut state = app.state.clone();
    let mut config = (*state.config).clone();
    config.cookie_secure = false;
    state.config = std::sync::Arc::new(config);

    let request = Request::builder()
        .method(Method::POST)
        .uri("/logout")
        .body(Body::empty())
        .unwrap();
    let res = tower::ServiceExt::oneshot(crate::routes::build_router(state), request)
        .await
        .unwrap();
    assert_eq!(cookies(&res).len(), 2);
    for cookie in cookies(&res) {
        assert!(!cookie.contains("Secure"), "{cookie}");
    }

    app.teardown().await;
}

#[tokio::test]
async fn every_response_carries_security_headers() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    // A page, a redirect, the API, a static file, and a 404.
    for uri in [
        "/login",
        "/",
        "/api/users",
        "/static/style.css",
        "/uploads/none.png",
    ] {
        let res = get(&app, uri).await;
        let headers = res.headers();
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("default-src 'self'"), "{uri}: {csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{uri}: {csp}");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{uri}");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY", "{uri}");
        assert_eq!(headers[header::REFERRER_POLICY], "same-origin", "{uri}");
    }
    app.teardown().await;
}

#[tokio::test]
async fn uploaded_svg_is_served_sandboxed() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let dir = app.state.uploads_dir.join("org");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    tokio::fs::write(dir.join("seal.svg"), "<svg><script>alert(1)</script></svg>")
        .await
        .unwrap();

    let res = get(&app, "/uploads/org/seal.svg").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/svg+xml");
    let policies: Vec<_> = res
        .headers()
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .collect();
    assert_eq!(policies.len(), 1);
    let csp = policies[0].to_str().unwrap();
    assert!(csp.contains("sandbox"), "{csp}");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(!csp.contains("allow-scripts"), "{csp}");

    app.teardown().await;
}
