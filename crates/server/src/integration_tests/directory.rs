//! Roles, departments, managers and leavers from Entra ID, against a
//! stand-in for Microsoft that signs real ID tokens.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

use axum::{
    Form, Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{departments, directory as repo, users};
use servcat_model::{Department, NewDepartment, NewUser, Role, SyncStatus, User};

use super::{
    approval_chains::{device_service, submit},
    harness::TestApp,
    web_flows::{Page, form, web},
};
use crate::{
    config::AzureSsoConfig,
    directory::{self, Directory},
    sso::SsoService,
};

static KEY: LazyLock<RsaPrivateKey> =
    LazyLock::new(|| RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap());

#[derive(Default)]
struct Microsoft {
    /// Graph users, in the shape Graph has them.
    people: Vec<JsonValue>,
    /// Not in the list yet, though they can be looked up.
    not_listed: Vec<String>,
    /// The claims of the next ID token.
    claims: JsonValue,
    refuse_managers: bool,
    refuse_everything: bool,
    /// Answers this many requests with "slow down" first.
    busy: usize,
}

type Shared = Arc<Mutex<Microsoft>>;

async fn token(
    State(ms): State<Shared>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<JsonValue> {
    if form["grant_type"] == "client_credentials" {
        assert!(form["scope"].ends_with("/.default"));
        return Json(json!({ "access_token": "graph-token", "expires_in": 3599 }));
    }
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some("k1".into());
    let der = KEY.to_pkcs1_der().unwrap();
    let key = jsonwebtoken::EncodingKey::from_rsa_der(der.as_bytes());
    let claims = ms.lock().unwrap().claims.clone();
    Json(json!({ "id_token": jsonwebtoken::encode(&header, &claims, &key).unwrap() }))
}

async fn keys() -> Json<JsonValue> {
    let part = |n: &rsa::BigUint| URL_SAFE_NO_PAD.encode(n.to_bytes_be());
    Json(json!({ "keys": [{ "kid": "k1", "n": part(KEY.n()), "e": part(KEY.e()) }] }))
}

/// What every Graph request goes through first.
fn gate(ms: &Shared, headers: &HeaderMap, query: &HashMap<String, String>) -> Option<Response> {
    assert_eq!(headers[header::AUTHORIZATION], "Bearer graph-token");
    let mut ms = ms.lock().unwrap();
    if ms.busy > 0 {
        ms.busy -= 1;
        let wait = [(header::RETRY_AFTER, "0")];
        return Some((StatusCode::TOO_MANY_REQUESTS, wait).into_response());
    }
    let expands = query.contains_key("$expand");
    (ms.refuse_everything || (ms.refuse_managers && expands))
        .then(|| StatusCode::FORBIDDEN.into_response())
}

fn answer(person: &JsonValue, query: &HashMap<String, String>) -> JsonValue {
    let mut person = person.clone();
    if !query.contains_key("$expand") {
        person.as_object_mut().unwrap().remove("manager");
    }
    person
}

/// Two to a page.
async fn list(
    State(ms): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(refusal) = gate(&ms, &headers, &query) {
        return refusal;
    }
    let ms = ms.lock().unwrap();
    let listed: Vec<_> = ms
        .people
        .iter()
        .filter(|p| !ms.not_listed.iter().any(|id| p["id"] == **id))
        .collect();
    let start: usize = query.get("$skiptoken").map_or(0, |s| s.parse().unwrap());
    let page: Vec<_> = listed
        .iter()
        .skip(start)
        .take(2)
        .map(|p| answer(p, &query))
        .collect();
    let mut body = json!({ "value": page });
    if start + 2 < listed.len() {
        let expand = if query.contains_key("$expand") {
            "&$expand=manager"
        } else {
            ""
        };
        let host = headers[header::HOST].to_str().unwrap();
        body["@odata.nextLink"] = json!(format!(
            "http://{host}/v1.0/users?$skiptoken={}{expand}",
            start + 2
        ));
    }
    Json(body).into_response()
}

async fn person(
    State(ms): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(refusal) = gate(&ms, &headers, &query) {
        return refusal;
    }
    match ms.lock().unwrap().people.iter().find(|p| p["id"] == *id) {
        Some(person) => Json(answer(person, &query)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct World {
    app: TestApp,
    ms: Shared,
    url: String,
    admin: String,
}

async fn setup() -> Option<World> {
    let mut app = TestApp::setup().await?;
    let ms = Shared::default();
    let router = Router::new()
        .route("/t/oauth2/v2.0/token", post(token))
        .route("/t/discovery/v2.0/keys", get(keys))
        .route("/v1.0/users", get(list))
        .route("/v1.0/users/{id}", get(person))
        .with_state(ms.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = AzureSsoConfig {
        tenant_id: "t".into(),
        client_id: "c".into(),
        client_secret: "s".into(),
        redirect_uri: "https://servcat.example/api/auth/sso/callback".into(),
        frontend_redirect_url: "https://servcat.example/login/sso/complete".into(),
        login_url: url.clone(),
        graph_url: url.clone(),
    };
    app.state.sso = Some(Arc::new(SsoService::new(config.clone())));
    app.state.directory = Some(Arc::new(Directory::new(config)));
    app.router = crate::routes::build_router(app.state.clone());
    let (_, admin) = app.user(Role::Admin).await;
    Some(World {
        app,
        ms,
        url,
        admin,
    })
}

impl World {
    /// Puts someone in Entra ID. `name` is also their id and address.
    fn add(&self, name: &str, department: Option<&str>, manager: Option<&str>) {
        self.ms.lock().unwrap().people.push(json!({
            "id": name, "mail": format!("{name}@example.com"),
            "userPrincipalName": format!("{name}@example.com"),
            "displayName": name, "department": department, "jobTitle": "Clerk",
            "accountEnabled": true, "manager": manager.map(|id| json!({ "id": id })),
        }));
    }

    fn change(&self, name: &str, field: &str, value: JsonValue) {
        let mut ms = self.ms.lock().unwrap();
        let person = ms.people.iter_mut().find(|p| p["id"] == name).unwrap();
        person[field] = value;
    }

    /// A ServCat account that has signed in with Microsoft before.
    async fn linked(&self, name: &str) -> User {
        self.account(name, Some(name), &[]).await
    }

    async fn account(&self, name: &str, subject: Option<&str>, roles: &[Role]) -> User {
        let new = NewUser {
            email: format!("{name}@example.com"),
            display_name: name.into(),
            password: None,
            external_idp_subject: subject.map(str::to_string),
            department_id: None,
            manager_user_id: None,
            roles: roles.to_vec(),
            role: None,
        };
        users::create(self.app.pool(), &new, None).await.unwrap()
    }

    async fn department(&self, name: &str) -> Department {
        let new = NewDepartment {
            name: name.into(),
            parent_department_id: None,
        };
        departments::create(self.app.pool(), &new).await.unwrap()
    }

    async fn user(&self, name: &str) -> User {
        self.find(name).await.expect(name)
    }

    async fn find(&self, name: &str) -> Option<User> {
        users::get_by_email(self.app.pool(), &format!("{name}@example.com"))
            .await
            .unwrap()
    }

    async fn api(&self, path: &str) -> (StatusCode, JsonValue) {
        let uri = format!("/api/admin/directory{path}");
        let method = if path.is_empty() {
            Method::GET
        } else {
            Method::POST
        };
        self.app.request(method, &uri, &self.admin, None).await
    }

    async fn turn_on(&self) {
        let (status, body) = self.api("/check").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = self.api("/apply").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Runs the next automatic sync as if it had come due.
    async fn sync(&self) -> SyncStatus {
        sqlx::query("UPDATE directory_sync_runs SET finished_at = finished_at - INTERVAL 7 HOUR")
            .execute(self.app.pool())
            .await
            .unwrap();
        assert!(directory::run_if_due(&self.app.state).await.unwrap());
        repo::last_run(self.app.pool())
            .await
            .unwrap()
            .unwrap()
            .status
    }

    async fn sign_in(&self, name: &str, extra: JsonValue) -> StatusCode {
        let get = async |uri: &str| {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            self.app.send_raw(request).await
        };
        let start = get("/api/auth/sso/login").await;
        let url = url::Url::parse(start.headers()["location"].to_str().unwrap()).unwrap();
        let sent: HashMap<_, _> = url.query_pairs().into_owned().collect();
        let mut claims = json!({
            "iss": format!("{}/t/v2.0", self.url), "aud": "c", "oid": name,
            "nonce": sent["nonce"], "email": format!("{name}@example.com"), "name": name,
            "exp": chrono::Utc::now().timestamp() + 600,
        });
        for (key, value) in extra.as_object().unwrap() {
            claims[key] = value.clone();
        }
        self.ms.lock().unwrap().claims = claims;
        let done = get(&format!(
            "/api/auth/sso/callback?code=x&state={}",
            sent["state"]
        ))
        .await;
        if done.status() != StatusCode::SEE_OTHER {
            return done.status();
        }
        let url = url::Url::parse(done.headers()["location"].to_str().unwrap()).unwrap();
        let code = url.query_pairs().next().unwrap().1.into_owned();
        let body = Some(json!({ "code": code }));
        self.app
            .request(Method::POST, "/api/auth/sso/token", "", body)
            .await
            .0
    }

    async fn map_roles(&self, mappings: JsonValue) -> (StatusCode, JsonValue) {
        let uri = "/api/admin/directory/role-mappings";
        self.app
            .request(Method::PUT, uri, &self.admin, Some(mappings))
            .await
    }

    async fn audited(&self, action: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = ?")
            .bind(action)
            .fetch_one(self.app.pool())
            .await
            .unwrap()
    }

    async fn post(&self, uri: &str, fields: &[(&str, &str)]) -> Page {
        let fields: Vec<_> = fields.iter().map(|(k, v)| (*k, v.to_string())).collect();
        let kind = Some("application/x-www-form-urlencoded");
        let token = &self.admin;
        web(&self.app, Method::POST, uri, token, kind, form(&fields)).await
    }

    async fn page(&self, uri: &str) -> String {
        let page = web(&self.app, Method::GET, uri, &self.admin, None, vec![]).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        page.body
    }
}

fn codes(plan: &JsonValue) -> Vec<&str> {
    let list = plan["exceptions"].as_array().unwrap();
    list.iter().map(|e| e["code"].as_str().unwrap()).collect()
}

/// The point of it all: nobody touches a new hire's account by hand.
#[tokio::test]
async fn a_new_hire_arrives_with_department_manager_and_roles() {
    let Some(w) = setup().await else { return };
    let clerk = w.department("County Clerk").await;
    w.add("boss", Some("county clerk "), None);
    w.add("hire", Some("County Clerk"), Some("boss"));
    w.turn_on().await;
    let mapping =
        json!([{ "claim_value": "GROUP-1", "role": "agent", "description": "Help desk" }]);
    assert_eq!(w.map_roles(mapping).await.0, StatusCode::OK);

    let groups = json!({ "groups": ["group-1", "group-2"] });
    assert_eq!(w.sign_in("hire", groups).await, StatusCode::OK);
    let hire = w.user("hire").await;
    let boss = w.user("boss").await;
    assert_eq!(hire.department_id, Some(clerk.id));
    assert_eq!(hire.manager_user_id, Some(boss.id));
    assert_eq!(hire.job_title.as_deref(), Some("Clerk"));
    assert_eq!(hire.roles.granted(), &[Role::Agent]);
    assert_eq!(boss.department_id, Some(clerk.id));

    // The manager's account was made for them; signing in lands on it.
    assert_eq!(w.sign_in("boss", json!({})).await, StatusCode::OK);
    assert_eq!(w.user("boss").await.id, boss.id);

    // So a request goes straight to them.
    let item = device_service(&w.app, &["manager"]).await;
    let token = w.app.token(&hire).await;
    let (status, _) = submit(&w.app, &item, &token).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        w.app
            .notified()
            .contains(&"approval:boss@example.com".to_string())
    );
    w.app.teardown().await;
}

#[tokio::test]
async fn signing_in_works_without_graph_or_with_sync_off() {
    let Some(w) = setup().await else { return };
    w.department("Roads").await;
    w.add("early", Some("Roads"), None);
    assert_eq!(w.sign_in("early", json!({})).await, StatusCode::OK);
    assert_eq!(w.user("early").await.department_id, None, "sync is off");

    w.turn_on().await;
    assert!(w.user("early").await.department_id.is_some());
    w.add("late", Some("Roads"), None);
    w.ms.lock().unwrap().refuse_everything = true;
    assert_eq!(w.sign_in("late", json!({})).await, StatusCode::OK);
    assert_eq!(w.user("late").await.department_id, None);
    w.ms.lock().unwrap().refuse_everything = false;
    assert_eq!(w.sync().await, SyncStatus::Applied);
    assert!(w.user("late").await.department_id.is_some());
    w.app.teardown().await;
}

#[tokio::test]
async fn nothing_changes_until_an_admin_has_seen_it() {
    let Some(w) = setup().await else { return };
    let (old, new) = (w.department("Old").await, w.department("Roads").await);
    w.add("boss", None, None);
    w.add("ann", Some("Roads"), Some("boss"));
    w.add("bob", Some("Parks & Rec"), None);
    let ann = w.linked("ann").await;
    users::set_department_and_manager(w.app.pool(), ann.id, Some(old.id), None)
        .await
        .unwrap();
    // Made ahead of time, by address.
    w.account("bob", None, &[]).await;

    assert_eq!(w.api("/apply").await.0, StatusCode::CONFLICT, "not checked");
    let (status, plan) = w.api("/check").await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(
        (&plan["matched"], &plan["unmatched"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(plan["create"][0]["name"], "boss");
    assert_eq!(plan["update"][0]["department"]["from"], "Old");
    assert_eq!(plan["update"][0]["manager"]["to"], "boss");
    let mut found = codes(&plan);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "no_department",
            "no_manager",
            "no_manager",
            "unknown_department"
        ]
    );
    assert_eq!(w.user("ann").await.department_id, Some(old.id));
    assert!(w.find("boss").await.is_none());
    assert!(!directory::run_if_due(&w.app.state).await.unwrap(), "off");
    let page = w.page("/admin/directory").await;
    for expected in [
        "department Old \u{2192} Roads; manager none \u{2192} boss",
        "Parks &amp; Rec",
        "Apply and keep in sync",
        "Not matched",
    ] {
        assert!(page.contains(expected), "{expected}: {page}");
    }

    // It has to be what they saw.
    w.change("ann", "department", json!("Old"));
    let (status, body) = w.api("/apply").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(w.find("boss").await.is_none());
    w.change("ann", "department", json!("Roads"));
    w.api("/check").await;
    let page = w.post("/admin/directory/apply", &[]).await;
    let done = "/admin/directory?done=applied";
    assert_eq!(page.location.as_deref(), Some(done), "{}", page.body);
    let ann = w.user("ann").await;
    assert_eq!(ann.department_id, Some(new.id));
    assert_eq!(ann.manager_user_id, Some(w.user("boss").await.id));
    assert_eq!(w.audited("directory.user.update").await, 3);
    assert_eq!(w.audited("directory.user.create").await, 1);
    assert_eq!(w.audited("settings.update").await, 1);
    assert!(w.page(done).await.contains("runs by itself"));

    // Nothing left to do.
    assert_eq!(w.sync().await, SyncStatus::Applied);
    assert_eq!(w.audited("directory.user.update").await, 3);
    assert!(
        !directory::run_if_due(&w.app.state).await.unwrap(),
        "too soon"
    );
    w.post("/admin/directory/turn-off", &[]).await;
    assert!(!directory::run_if_due(&w.app.state).await.unwrap(), "off");
    w.app.teardown().await;
}

#[tokio::test]
async fn blanks_in_entra_id_do_not_erase_what_was_set_by_hand() {
    let Some(w) = setup().await else { return };
    let roads = w.department("Roads").await;
    let (ann, cat) = (w.linked("ann").await, w.linked("cat").await);
    w.add("ann", None, None);
    w.add("cat", None, Some("cat"));
    users::set_department_and_manager(w.app.pool(), ann.id, Some(roads.id), Some(cat.id))
        .await
        .unwrap();
    w.turn_on().await;
    let ann = w.user("ann").await;
    assert_eq!(
        (ann.department_id, ann.manager_user_id),
        (Some(roads.id), Some(cat.id))
    );
    assert_eq!(w.user("cat").await.manager_user_id, None, "not their own");
    w.app.teardown().await;
}

#[tokio::test]
async fn department_names_can_be_matched_up() {
    let Some(w) = setup().await else { return };
    let roads = w.department("Road & Bridge").await;
    for (name, department) in [("ann", "R&B"), ("bob", "Contractors"), ("cat", "Library")] {
        w.linked(name).await;
        w.add(name, Some(department), None);
    }
    w.api("/check").await;
    let id = roads.id.to_string();
    let page = w
        .post(
            "/admin/directory/departments",
            &[
                ("name", "r&b"),
                ("target", &id),
                ("name", "Contractors"),
                ("target", "none"),
                ("name", "Library"),
                ("target", "create"),
            ],
        )
        .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert_eq!(w.api("/apply").await.0, StatusCode::CONFLICT, "out of date");
    let (_, plan) = w.api("/check").await;
    assert!(!codes(&plan).contains(&"unknown_department"), "{plan}");
    w.turn_on().await;
    assert_eq!(w.user("ann").await.department_id, Some(roads.id));
    assert_eq!(w.user("bob").await.department_id, None);
    let library = departments::get_by_name(w.app.pool(), "Library").await;
    assert_eq!(
        w.user("cat").await.department_id,
        library.unwrap().map(|d| d.id)
    );

    // Deleting the department forgets the match.
    departments::delete(w.app.pool(), roads.id).await.unwrap();
    let (_, plan) = w.api("/check").await;
    assert!(codes(&plan).contains(&"unknown_department"), "{plan}");
    let bad = w
        .post(
            "/admin/directory/departments",
            &[("name", "x"), ("target", "y")],
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    w.app.teardown().await;
}

#[tokio::test]
async fn leavers_are_deactivated_and_signed_out() {
    let Some(w) = setup().await else { return };
    for name in ["ann", "bob", "cat"] {
        w.add(name, None, None);
        w.linked(name).await;
    }
    w.linked("new").await;
    w.add("new", None, None);
    w.ms.lock().unwrap().not_listed.push("new".into());
    w.turn_on().await;
    let ann = w.user("ann").await;
    let (access, refresh) = crate::auth::issue_token_pair(&w.app.state, &ann)
        .await
        .unwrap();

    w.change("ann", "accountEnabled", json!(false));
    w.ms.lock().unwrap().people.retain(|p| p["id"] != "bob");
    assert_eq!(w.sync().await, SyncStatus::Applied);
    assert!(!w.user("ann").await.is_active);
    assert!(!w.user("bob").await.is_active, "deleted");
    assert!(w.user("new").await.is_active, "only missing from the list");
    assert_eq!(w.audited("directory.user.deactivate").await, 2);
    let (status, _) = w
        .app
        .request(Method::GET, "/api/users/me", &access, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let renewed = crate::auth::redeem_refresh_token(w.app.pool(), &refresh).await;
    assert!(renewed.is_err());

    // Back from leave.
    w.change("ann", "accountEnabled", json!(true));
    w.sync().await;
    assert!(w.user("ann").await.is_active);

    // But an admin's own decision stands.
    let (id, uri) = (ann.id, format!("/api/users/{}/deactivate", ann.id));
    w.app.request(Method::POST, &uri, &w.admin, None).await;
    w.sync().await;
    let ann = users::get_by_id(w.app.pool(), id).await.unwrap().unwrap();
    assert!(!ann.is_active);
    w.app.teardown().await;
}

#[tokio::test]
async fn servcat_is_never_left_without_a_way_in() {
    let Some(w) = setup().await else { return };
    // The harness's own admin isn't in Entra ID, so retire it.
    let roots: Vec<User> = users::list(w.app.pool(), true).await.unwrap();
    let boss = w.account("boss", Some("boss"), &[Role::Admin]).await;
    let spare = w.account("spare", Some("spare"), &[]).await;
    users::set_break_glass(w.app.pool(), spare.id, true)
        .await
        .unwrap();
    w.add("boss", None, None);
    w.add("spare", None, None);
    w.turn_on().await;
    users::deactivate(w.app.pool(), roots[0].id).await.unwrap();
    w.change("boss", "accountEnabled", json!(false));
    w.change("spare", "accountEnabled", json!(false));
    w.sync().await;
    assert!(w.user("boss").await.is_active);
    assert!(w.user("spare").await.is_active);
    let run = directory::status(&w.app.state).await.unwrap().last_run;
    let kept = run.unwrap().plan.unwrap().exceptions;
    assert_eq!(kept.iter().filter(|e| e.code == "kept_active").count(), 2);

    // Nor by losing a group.
    let boss_token = w.app.token(&boss).await;
    let uri = "/api/admin/directory/role-mappings";
    let body = json!([{ "claim_value": "admins", "role": "admin" }]);
    w.app
        .request(Method::PUT, uri, &boss_token, Some(body))
        .await;
    sqlx::query("UPDATE user_roles SET from_directory = TRUE")
        .execute(w.app.pool())
        .await
        .unwrap();
    assert_eq!(w.sign_in("boss", json!({})).await, StatusCode::OK);
    assert!(w.user("boss").await.is_admin());
    w.app.teardown().await;
}

#[tokio::test]
async fn a_sync_that_would_deactivate_many_waits_for_an_admin() {
    let Some(w) = setup().await else { return };
    for n in 0..8 {
        let name = format!("p{n}");
        w.add(&name, None, None);
        w.linked(&name).await;
    }
    w.turn_on().await;
    for n in 0..6 {
        w.change(&format!("p{n}"), "accountEnabled", json!(false));
    }
    w.change("p7", "jobTitle", json!("Chief"));
    assert_eq!(w.sync().await, SyncStatus::Held);
    assert!(w.user("p0").await.is_active);
    assert_eq!(w.user("p7").await.job_title.as_deref(), Some("Clerk"));
    let mails = |w: &World| {
        let sent = w.app.notified();
        sent.iter()
            .filter(|n| n.contains("needs attention"))
            .count()
    };
    assert_eq!(mails(&w), 1);
    assert_eq!(w.sync().await, SyncStatus::Held);
    assert_eq!(mails(&w), 1, "once");
    let page = w.page("/admin/directory").await;
    assert!(page.contains("would deactivate 6 of the 8"), "{page}");
    let page = w.page("/admin/routing").await;
    assert!(page.contains("would deactivate 6 of the 8"), "{page}");

    w.turn_on().await;
    assert!(!w.user("p0").await.is_active);
    assert_eq!(w.user("p7").await.job_title.as_deref(), Some("Chief"));
    w.app.teardown().await;
}

#[tokio::test]
async fn trouble_with_microsoft_changes_nothing_and_says_why() {
    let Some(w) = setup().await else { return };
    let roads = w.department("Roads").await;
    for name in ["ann", "bob", "cat"] {
        w.add(name, Some("Roads"), Some("ann"));
        w.linked(name).await;
    }
    w.ms.lock().unwrap().refuse_everything = true;
    let (status, body) = w.api("/check").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("User.Read.All"));
    let page = w.post("/admin/directory/check", &[]).await;
    assert!(page.body.contains("User.Read.All, with admin consent"));

    // Allowed to list people, but not their managers.
    {
        let mut ms = w.ms.lock().unwrap();
        ms.refuse_everything = false;
        ms.refuse_managers = true;
        ms.busy = 2;
    }
    let (_, plan) = w.api("/check").await;
    assert_eq!(codes(&plan), ["managers_unreadable"], "{plan}");
    w.turn_on().await;
    let bob = w.user("bob").await;
    assert_eq!(
        (bob.department_id, bob.manager_user_id),
        (Some(roads.id), None)
    );
    w.ms.lock().unwrap().refuse_managers = false;
    w.sync().await;
    assert!(w.user("bob").await.manager_user_id.is_some());

    // An empty or failing answer is not a mass departure.
    w.ms.lock().unwrap().refuse_everything = true;
    assert_eq!(w.sync().await, SyncStatus::Failed);
    let people = std::mem::take(&mut w.ms.lock().unwrap().people);
    w.ms.lock().unwrap().refuse_everything = false;
    assert_eq!(w.sync().await, SyncStatus::Failed);
    assert!(w.user("ann").await.is_active);
    w.ms.lock().unwrap().people = people;
    assert_eq!(w.sync().await, SyncStatus::Applied);
    w.app.teardown().await;
}

#[tokio::test]
async fn roles_follow_groups_but_leave_hand_given_ones_alone() {
    let Some(w) = setup().await else { return };
    let mappings = json!([
        { "claim_value": "g-agents", "role": "agent" },
        { "claim_value": "Approver", "role": "approver" },
        { "claim_value": "g-heads", "role": "department_head" },
    ]);
    assert_eq!(w.map_roles(mappings).await.0, StatusCode::OK);
    let ann = w.account("ann", Some("ann"), &[Role::Approver]).await;
    let all = json!({ "groups": ["g-agents", "g-heads"], "roles": ["Approver"] });
    w.sign_in("ann", all).await;
    let all_roles = [Role::Approver, Role::DepartmentHead, Role::Agent];
    assert_eq!(w.user("ann").await.roles.granted(), &all_roles);
    assert!(
        w.page("/admin/users")
            .await
            .contains("Agent (from Microsoft)")
    );

    // Too many groups to list: nothing is known, so nothing is taken away.
    let overage = json!({ "_claim_names": { "groups": "src1" } });
    w.sign_in("ann", overage).await;
    assert_eq!(w.user("ann").await.roles.granted(), &all_roles);
    assert_eq!(w.audited("directory.role.incomplete").await, 1);

    // A sitting head stays one.
    let roads = w.department("Roads").await;
    departments::set_head(w.app.pool(), roads.id, Some(ann.id), None, false)
        .await
        .unwrap();
    w.sign_in("ann", json!({})).await;
    let kept = [Role::Approver, Role::DepartmentHead];
    assert_eq!(w.user("ann").await.roles.granted(), &kept);
    departments::set_head(w.app.pool(), roads.id, None, None, false)
        .await
        .unwrap();
    w.sign_in("ann", json!({})).await;
    assert_eq!(w.user("ann").await.roles.granted(), &[Role::Approver]);

    for (bad, status) in [
        (
            json!([{ "claim_value": " ", "role": "agent" }]),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!([{ "claim_value": "x", "role": "requester" }]),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!([{ "claim_value": "x", "role": "agent" }, { "claim_value": "X", "role": "agent" }]),
            StatusCode::CONFLICT,
        ),
    ] {
        assert_eq!(w.map_roles(bad).await.0, status);
    }
    let add = [
        ("claim_value", "g-new"),
        ("role", "admin"),
        ("description", "Ops"),
    ];
    w.post("/admin/directory/roles", &add).await;
    assert!(w.page("/admin/directory").await.contains("Ops<br>"));
    w.post("/admin/directory/roles/remove", &add).await;
    assert_eq!(repo::role_mappings(w.app.pool()).await.unwrap().len(), 3);
    w.app.teardown().await;
}

#[tokio::test]
async fn requests_stuck_on_a_leaver_are_reported() {
    let Some(w) = setup().await else { return };
    w.add("boss", None, None);
    w.add("ann", None, Some("boss"));
    w.linked("ann").await;
    w.turn_on().await;
    let item = device_service(&w.app, &["manager"]).await;
    let token = w.app.token(&w.user("ann").await).await;
    let (_, instance) = submit(&w.app, &item, &token).await;
    let link = format!("/requests/{}", instance["id"].as_str().unwrap());
    assert!(!w.page("/admin/routing").await.contains(&link));
    w.change("boss", "accountEnabled", json!(false));
    w.sync().await;
    let page = w.page("/admin/routing").await;
    assert!(
        page.contains(&link) && page.contains("waiting on boss"),
        "{page}"
    );
    assert!(page.contains("manager in Entra ID, boss, is disabled there"));
    w.app.teardown().await;
}

#[tokio::test]
async fn the_migration_can_be_undone_and_redone() {
    let Some(w) = setup().await else { return };
    let ann = w.account("ann", Some("ann"), &[Role::Agent]).await;
    let pool = w.app.pool();
    servcat_db::MIGRATOR.undo(pool, 23).await.unwrap();
    servcat_db::MIGRATOR.run(pool).await.unwrap();
    let after = users::get_by_id(pool, ann.id).await.unwrap().unwrap();
    assert_eq!(after.roles.granted(), &[Role::Agent]);
    assert!(after.directory_roles.granted().is_empty());
    assert!(w.page("/admin/directory").await.contains("User.Read.All"));
    w.app.teardown().await;
}
