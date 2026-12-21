//! Failed sign-ins slow down further ones, without letting a stranger lock
//! anyone out from their own desk.

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;
use servcat_db::repositories::users;
use servcat_model::{Role, User};

use super::{
    harness::TestApp,
    web_flows::{form, web},
};

const PASSWORD: &str = "correct horse battery";
const HOME: &str = "203.0.113.1";
const ELSEWHERE: &str = "203.0.113.2";

async fn person(app: &TestApp) -> User {
    let (user, _) = app.user(Role::Requester).await;
    let hash = crate::auth::hash_password(PASSWORD).unwrap();
    users::set_password_hash(app.pool(), user.id, &hash)
        .await
        .unwrap();
    user
}

/// Signs in through the API from `address`, by way of a local proxy.
async fn sign_in(app: &TestApp, email: &str, password: &str, address: &str) -> StatusCode {
    let mut request = Request::post("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", address)
        .body(Body::from(
            json!({ "email": email, "password": password }).to_string(),
        ))
        .unwrap();
    let peer: std::net::SocketAddr = "172.18.0.3:5000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = app.send_raw(request).await;
    let status = response.status();
    let retry_after = response.headers().get(header::RETRY_AFTER);
    assert_eq!(
        retry_after.is_some(),
        status == StatusCode::TOO_MANY_REQUESTS
    );
    if let Some(seconds) = retry_after {
        let seconds: u64 = seconds.to_str().unwrap().parse().unwrap();
        assert!((1..=901).contains(&seconds), "{seconds}");
    }
    status
}

async fn fail(app: &TestApp, email: &str, address: &str, times: usize) {
    for n in 1..=times {
        let status = sign_in(app, email, "wrong", address).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "failure {n}");
    }
}

/// As if every current block had run out.
async fn wait_out(app: &TestApp) {
    sqlx::query("UPDATE login_limits SET blocked_until = NULL")
        .execute(app.pool())
        .await
        .unwrap();
}

async fn audited(app: &TestApp, action: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = ?")
        .bind(action)
        .fetch_one(app.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn five_failures_block_that_account_from_that_address_only() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let user = person(&app).await;
    let other = person(&app).await;

    // A typo or two, then the right password, starts the count over.
    fail(&app, &user.email, HOME, 4).await;
    assert_eq!(
        sign_in(&app, &user.email, PASSWORD, HOME).await,
        StatusCode::OK
    );
    fail(&app, &user.email, HOME, 4).await;
    let blocked = StatusCode::TOO_MANY_REQUESTS;
    assert_eq!(sign_in(&app, &user.email, "wrong", HOME).await, blocked);
    let shouted = user.email.to_uppercase();
    for email in [&user.email, &shouted] {
        assert_eq!(sign_in(&app, email, PASSWORD, HOME).await, blocked);
    }
    assert_eq!(audited(&app, "auth.login.failed").await, 9);
    assert_eq!(audited(&app, "auth.login.blocked").await, 1);

    assert_eq!(
        sign_in(&app, &other.email, PASSWORD, HOME).await,
        StatusCode::OK,
        "a colleague at the same address"
    );
    assert_eq!(
        sign_in(&app, &user.email, PASSWORD, ELSEWHERE).await,
        StatusCode::OK,
        "the same person somewhere else"
    );

    // Once the block is over, one more failure starts a longer one.
    wait_out(&app).await;
    assert_eq!(sign_in(&app, &user.email, "wrong", HOME).await, blocked);
    wait_out(&app).await;
    assert_eq!(
        sign_in(&app, &user.email, PASSWORD, HOME).await,
        StatusCode::OK
    );
    fail(&app, &user.email, HOME, 4).await;

    app.teardown().await;
}

#[tokio::test]
async fn an_unknown_address_is_blocked_just_like_a_real_one() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    fail(&app, "nobody@example.com", HOME, 4).await;
    for _ in 0..2 {
        assert_eq!(
            sign_in(&app, "Nobody@example.com ", "wrong", HOME).await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
    let (stored,): (String,) = sqlx::query_as("SELECT GROUP_CONCAT(id) FROM login_limits")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert!(!stored.contains("nobody"), "only hashes are kept");
    app.teardown().await;
}

#[tokio::test]
async fn guessing_from_many_addresses_and_at_many_accounts_is_blocked_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let user = person(&app).await;
    for n in 1..=20 {
        let status = sign_in(&app, &user.email, "wrong", &format!("198.51.100.{n}")).await;
        assert_eq!(status == StatusCode::TOO_MANY_REQUESTS, n == 20, "{n}");
    }
    assert_eq!(
        sign_in(&app, &user.email, PASSWORD, HOME).await,
        StatusCode::TOO_MANY_REQUESTS
    );

    // One password tried on everybody. A valid account of one's own along
    // the way doesn't reset it.
    let own = person(&app).await;
    for n in 1..=100 {
        if n == 50 {
            assert_eq!(
                sign_in(&app, &own.email, PASSWORD, ELSEWHERE).await,
                StatusCode::OK
            );
        }
        let status = sign_in(&app, &format!("p{n}@example.com"), "wrong", ELSEWHERE).await;
        assert_eq!(status == StatusCode::TOO_MANY_REQUESTS, n == 100, "{n}");
    }
    assert_eq!(
        sign_in(&app, &own.email, PASSWORD, ELSEWHERE).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        sign_in(&app, &own.email, PASSWORD, HOME).await,
        StatusCode::OK
    );
    app.teardown().await;
}

#[tokio::test]
async fn simultaneous_guesses_share_one_allowance() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let app = std::sync::Arc::new(app);
    let user = person(&app).await;
    let mut guesses = tokio::task::JoinSet::new();
    for _ in 0..30 {
        let (app, email) = (app.clone(), user.email.clone());
        guesses.spawn(async move { sign_in(&app, &email, "wrong", HOME).await });
    }
    let statuses = guesses.join_all().await;
    assert!(
        statuses
            .iter()
            .all(|s| [StatusCode::UNAUTHORIZED, StatusCode::TOO_MANY_REQUESTS].contains(s)),
        "{statuses:?}"
    );
    assert_eq!(
        audited(&app, "auth.login.failed").await,
        5,
        "only five passwords were ever checked"
    );
    std::sync::Arc::into_inner(app).unwrap().teardown().await;
}

#[tokio::test]
async fn the_login_page_says_how_long_and_a_password_reset_lifts_it() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let user = person(&app).await;
    let post = async |password: &str| {
        let body = form(&[
            ("email", user.email.clone()),
            ("password", password.into()),
            ("next", "/requests".into()),
        ]);
        let ct = Some("application/x-www-form-urlencoded");
        let page = web(&app, Method::POST, "/login", "", ct, body).await;
        page.location.unwrap()
    };
    for _ in 0..4 {
        assert_eq!(post("wrong").await, "/login?error=1&next=/requests");
    }
    for (uri, message) in [
        (
            "/login?error=1&next=/requests",
            "Incorrect email or password",
        ),
        ("/login?reset=1", "Your password has been changed"),
    ] {
        let page = web(&app, Method::GET, uri, "", None, vec![]).await;
        assert_eq!(page.status, StatusCode::OK, "{uri}: {}", page.body);
        assert!(page.body.contains(message), "{uri}");
    }
    post("wrong").await;
    let location = post(PASSWORD).await;
    assert_eq!(location, "/login?wait=1&next=/requests");
    let page = web(&app, Method::GET, &location, "", None, vec![]).await;
    assert!(
        page.body.contains("Try again in 1 minute."),
        "{}",
        page.body
    );

    let token = "a".repeat(64);
    sqlx::query(
        "INSERT INTO password_resets (id, user_id, token_hash, expires_at) \
         VALUES (?, ?, SHA2(?, 256), CURRENT_TIMESTAMP + INTERVAL 1 HOUR)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(user.id)
    .bind(&token)
    .execute(app.pool())
    .await
    .unwrap();
    let new = "a brand new passphrase";
    crate::auth::reset_password(&app.state, &token, new, &Default::default())
        .await
        .unwrap();
    assert_eq!(post(new).await, "/requests");
    app.teardown().await;
}
