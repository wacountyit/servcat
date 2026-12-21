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

/// Loads a page as a browser whose access token has expired.
async fn page_with_refresh_token(app: &TestApp, token: &str) -> Response {
    app.send_raw(
        Request::builder()
            .uri("/requests")
            .header(header::COOKIE, format!("sc_at=expired; sc_rt={token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn refresh_token(app: &TestApp, user: &servcat_model::User) -> String {
    crate::auth::issue_token_pair(&app.state, user)
        .await
        .unwrap()
        .1
}

#[tokio::test]
async fn pages_loaded_at_once_all_survive_the_session_refresh() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let app = std::sync::Arc::new(app);
    let (user, _) = app.user(Role::Requester).await;
    let token = refresh_token(&app, &user).await;

    let mut pages = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (app, token) = (app.clone(), token.clone());
        pages.spawn(async move { page_with_refresh_token(&app, &token).await });
    }
    let mut responses = pages.join_all().await;
    // And one that starts after the others have finished.
    responses.push(page_with_refresh_token(&app, &token).await);
    for res in &responses {
        assert_eq!(res.status(), StatusCode::OK);
        // Whichever response the browser hears last, its cookie works.
        let new = cookies(res)
            .into_iter()
            .find_map(|c| c.strip_prefix("sc_rt="))
            .and_then(|c| c.split(';').next())
            .unwrap();
        assert_ne!(new, token);
        assert_eq!(
            page_with_refresh_token(&app, new).await.status(),
            StatusCode::OK
        );
    }

    // Shortly afterwards the old token is dead, and trying it revives nothing.
    sqlx::query("UPDATE sessions SET rotated_at = rotated_at - INTERVAL 61 SECOND")
        .execute(app.pool())
        .await
        .unwrap();
    for _ in 0..2 {
        let res = page_with_refresh_token(&app, &token).await;
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
        assert_eq!(res.headers()[header::LOCATION], "/login?next=/requests");
    }
    std::sync::Arc::into_inner(app).unwrap().teardown().await;
}

#[tokio::test]
async fn signing_out_ends_a_just_refreshed_token_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (user, _) = app.user(Role::Requester).await;

    // Used moments ago, so within its grace period; and never used.
    for used in [true, false] {
        let token = refresh_token(&app, &user).await;
        if used {
            let res = page_with_refresh_token(&app, &token).await;
            assert_eq!(res.status(), StatusCode::OK);
        }
        let logout = Request::builder()
            .method(Method::POST)
            .uri("/logout")
            .header(header::COOKIE, format!("sc_rt={token}"))
            .body(Body::empty())
            .unwrap();
        app.send_raw(logout).await;
        let res = page_with_refresh_token(&app, &token).await;
        assert_eq!(res.status(), StatusCode::SEE_OTHER, "used: {used}");
    }

    // The same goes for being signed out everywhere (password reset,
    // deactivation).
    let token = refresh_token(&app, &user).await;
    page_with_refresh_token(&app, &token).await;
    crate::auth::revoke_all_sessions(app.pool(), user.id)
        .await
        .unwrap();
    let res = page_with_refresh_token(&app, &token).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    app.teardown().await;
}
