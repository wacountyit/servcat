//! Requiring single sign-on: passwords stop working except for emergency
//! accounts, and there's always one of those.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{org_settings, users};
use servcat_model::{Role, User};

use super::{
    harness::TestApp,
    web_flows::{form, web},
};
use crate::{config::AzureSsoConfig, sso::SsoService};

const PASSWORD: &str = "correct horse battery";
const FORM: Option<&str> = Some("application/x-www-form-urlencoded");

async fn setup() -> Option<TestApp> {
    let mut app = TestApp::setup().await?;
    app.state.sso = Some(Arc::new(SsoService::new(AzureSsoConfig {
        tenant_id: "t".into(),
        client_id: "c".into(),
        client_secret: "s".into(),
        redirect_uri: "https://servcat.example/api/auth/sso/callback".into(),
        frontend_redirect_url: "https://servcat.example/login/sso/complete".into(),
        login_url: "http://127.0.0.1:9".into(),
        graph_url: "http://127.0.0.1:9".into(),
    })));
    app.router = crate::routes::build_router(app.state.clone());
    Some(app)
}

async fn with_password(app: &TestApp, role: Role) -> (User, String) {
    let (user, token) = app.user(role).await;
    let hash = crate::auth::hash_password(PASSWORD).unwrap();
    users::set_password_hash(app.pool(), user.id, &hash)
        .await
        .unwrap();
    (user, token)
}

async fn sign_in(app: &TestApp, user: &User) -> StatusCode {
    let body = json!({ "email": user.email, "password": PASSWORD });
    app.request(Method::POST, "/api/auth/login", "", Some(body))
        .await
        .0
}

async fn require_sso(app: &TestApp, admin: &str, on: bool) -> (StatusCode, JsonValue) {
    let body = Some(json!({ "sso_only": on }));
    app.request(Method::PATCH, "/api/admin/settings", admin, body)
        .await
}

async fn mark(app: &TestApp, admin: &str, user: &User, on: bool) -> StatusCode {
    let uri = format!("/api/users/{}", user.id);
    let body = Some(json!({ "break_glass": on }));
    app.request(Method::PATCH, &uri, admin, body).await.0
}

async fn refreshes(app: &TestApp, token: &str) -> bool {
    crate::auth::redeem_refresh_token(app.pool(), token)
        .await
        .is_ok()
}

#[tokio::test]
async fn passwords_stop_working_except_for_emergency_accounts() {
    let Some(app) = setup().await else {
        return;
    };
    let (keeper, admin) = with_password(&app, Role::Admin).await;
    let (person, _) = with_password(&app, Role::Requester).await;
    let session = async |user: &User| {
        let pair = crate::auth::issue_token_pair(&app.state, user).await;
        pair.unwrap().1
    };
    let (keeper_session, person_session) = (session(&keeper).await, session(&person).await);

    // Not before there's an emergency account.
    assert_eq!(
        require_sso(&app, &admin, true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(sign_in(&app, &person).await, StatusCode::OK);
    assert_eq!(mark(&app, &admin, &keeper, true).await, StatusCode::OK);
    let (status, settings) = require_sso(&app, &admin, true).await;
    assert_eq!(
        (status, &settings["sso_only"]),
        (StatusCode::OK, &json!(true))
    );

    assert_eq!(sign_in(&app, &person).await, StatusCode::UNAUTHORIZED);
    assert_eq!(sign_in(&app, &keeper).await, StatusCode::OK);
    let reason: String = sqlx::query_scalar(
        "SELECT CAST(JSON_VALUE(metadata_json, '$.reason') AS CHAR) FROM audit_log \
         WHERE action = 'auth.login.failed'",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(reason, "sso_required");
    assert!(!refreshes(&app, &person_session).await, "signed out");
    assert!(refreshes(&app, &keeper_session).await);

    // Single sign-on itself is unaffected.
    crate::auth::authenticate_sso(app.pool(), person.id, &Default::default())
        .await
        .unwrap();

    // Nor is there a way around it through a reset link or registering.
    for (user, allowed) in [(&person, false), (&keeper, true)] {
        let token = format!("{:064}", user.id.simple());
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
        let result =
            crate::auth::reset_password(&app.state, &token, PASSWORD, &Default::default()).await;
        assert_eq!(result.is_ok(), allowed, "{result:?}");
    }
    let signup = json!({ "allow_local_signup": true });
    app.request(Method::PATCH, "/api/admin/settings", &admin, Some(signup))
        .await;
    let new = json!({ "email": "n@example.com", "display_name": "N", "password": PASSWORD });
    let (status, _) = app
        .request(Method::POST, "/api/auth/register", "", Some(new))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, config) = app.request(Method::GET, "/api/config", "", None).await;
    assert_eq!(config["allow_local_signup"], false);
    assert_eq!(config["sso_only"], true);

    // Back off again.
    assert_eq!(require_sso(&app, &admin, false).await.0, StatusCode::OK);
    assert_eq!(sign_in(&app, &person).await, StatusCode::OK);
    app.teardown().await;
}

#[tokio::test]
async fn the_last_emergency_admin_cannot_be_lost() {
    let Some(app) = setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (keeper, _) = with_password(&app, Role::Admin).await;
    let (helper, _) = with_password(&app, Role::Requester).await;
    let (no_password, _) = app.user(Role::Admin).await;

    assert_eq!(
        mark(&app, &admin, &no_password, true).await,
        StatusCode::BAD_REQUEST
    );
    // An emergency account that isn't an admin couldn't fix anything.
    assert_eq!(mark(&app, &admin, &helper, true).await, StatusCode::OK);
    assert_eq!(
        require_sso(&app, &admin, true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(mark(&app, &admin, &keeper, true).await, StatusCode::OK);
    assert_eq!(require_sso(&app, &admin, true).await.0, StatusCode::OK);

    let keeper_uri = format!("/api/users/{}", keeper.id);
    for change in [
        json!({ "break_glass": false }),
        json!({ "is_active": false }),
        json!({ "roles": ["agent"] }),
    ] {
        let (status, body) = app
            .request(Method::PATCH, &keeper_uri, &admin, Some(change.clone()))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{change}: {body}");
    }
    let deactivate = format!("{keeper_uri}/deactivate");
    let (status, _) = app.request(Method::POST, &deactivate, &admin, None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Unmarking one that isn't needed signs it out.
    let session = crate::auth::issue_token_pair(&app.state, &helper)
        .await
        .unwrap()
        .1;
    assert_eq!(mark(&app, &admin, &helper, false).await, StatusCode::OK);
    assert!(!refreshes(&app, &session).await);
    assert_eq!(sign_in(&app, &helper).await, StatusCode::UNAUTHORIZED);
    app.teardown().await;
}

#[tokio::test]
async fn the_pages_cover_all_of_it() {
    let Some(app) = setup().await else {
        return;
    };
    let (keeper, admin) = with_password(&app, Role::Admin).await;
    let get = async |uri: &str| web(&app, Method::GET, uri, &admin, None, vec![]).await.body;
    let post = async |uri: &str, fields: &[(&str, &str)]| {
        let fields: Vec<_> = fields.iter().map(|(k, v)| (*k, v.to_string())).collect();
        web(&app, Method::POST, uri, &admin, FORM, form(&fields)).await
    };
    let settings = [
        ("app_name", "Kept"),
        ("timezone", "UTC"),
        ("sso_only", "true"),
    ];
    let page = post("/admin/settings", &settings).await;
    assert!(page.body.contains("Not saved: first mark"), "{}", page.body);
    assert!(page.body.contains("value=\"Kept\""));
    assert!(!org_settings::get(app.pool()).await.unwrap().sso_only);

    assert!(!get("/login").await.contains("<details"));
    let update = format!("/admin/users/{}/update", keeper.id);
    let fields = [
        ("roles_submitted", "1"),
        ("role", "admin"),
        ("is_active", "true"),
        ("break_glass", "true"),
    ];
    assert_eq!(post(&update, &fields).await.status, StatusCode::SEE_OTHER);
    assert!(get("/admin/users").await.contains("Emergency account"));
    let page = post("/admin/settings", &settings).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);

    let login = web(&app, Method::GET, "/login?error=1", "", None, vec![]).await;
    assert!(login.body.contains("<details"));
    assert!(login.body.contains("everyone else signs in with Microsoft"));

    // Leaving the box unticked would lose the last one.
    let page = post(&update, &fields[..3]).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.body.contains("only emergency account"));

    // New people don't need a password now; a short one is still refused.
    let mut new = vec![("email", "new@example.com"), ("display_name", "New")];
    let page = post("/admin/users", &new).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    let made = users::get_by_email(app.pool(), "new@example.com").await;
    assert!(made.unwrap().unwrap().password_hash.is_none());
    new[0].1 = "new2@example.com";
    new.push(("password", "short"));
    assert_eq!(
        post("/admin/users", &new).await.status,
        StatusCode::BAD_REQUEST
    );
    app.teardown().await;
}

#[tokio::test]
async fn sso_must_exist_to_be_required_but_not_to_stop_requiring_it() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (keeper, admin) = with_password(&app, Role::Admin).await;
    mark(&app, &admin, &keeper, true).await;
    assert_eq!(
        require_sso(&app, &admin, true).await.0,
        StatusCode::BAD_REQUEST
    );
    // Its configuration was removed while it was required.
    sqlx::query("UPDATE org_settings SET sso_only = TRUE")
        .execute(app.pool())
        .await
        .unwrap();
    assert_eq!(sign_in(&app, &keeper).await, StatusCode::OK);
    assert_eq!(require_sso(&app, &admin, false).await.0, StatusCode::OK);
    app.teardown().await;
}

#[tokio::test]
async fn admins_are_reminded_of_the_setup_password_until_it_changes() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (setup, _) = with_password(&app, Role::Admin).await;
    let (_, admin) = app.user(Role::Admin).await;
    let reminded = async || {
        let page = web(&app, Method::GET, "/admin/users", &admin, None, vec![]).await;
        page.body.contains("password ServCat was installed with")
    };
    assert!(!reminded().await);
    users::mark_setup_password(app.pool(), setup.id)
        .await
        .unwrap();
    assert!(reminded().await);
    let uri = format!("/api/users/{}/deactivate", setup.id);
    app.request(Method::POST, &uri, &admin, None).await;
    assert!(!reminded().await, "deactivated");

    sqlx::query("UPDATE users SET is_active = TRUE")
        .execute(app.pool())
        .await
        .unwrap();
    assert!(reminded().await);
    users::set_password_hash(app.pool(), setup.id, "changed")
        .await
        .unwrap();
    assert!(!reminded().await, "changed");
    app.teardown().await;
}
