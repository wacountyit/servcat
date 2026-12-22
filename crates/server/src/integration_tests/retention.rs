//! Clearing old requests down to a stub.

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_model::{
    FileConstraints, FormField, InputType, Role, ServiceCatalogItem, ServiceKind, Step, StepKind,
};
use uuid::Uuid;

use super::{
    approval_chains::{decide, device_service, inbox, org, submit},
    harness::{Mock, TestApp},
    lifecycle::{get, post},
};
use crate::retention;

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];

async fn sql(app: &TestApp, query: &str) {
    sqlx::query(query).execute(app.pool()).await.unwrap();
}

/// As if everything so far had happened `months` ago.
async fn age(app: &TestApp, months: i32) {
    sql(
        app,
        &format!(
            "UPDATE workflow_instances SET \
                completed_at = completed_at - INTERVAL {months} MONTH, \
                updated_at = updated_at - INTERVAL {months} MONTH"
        ),
    )
    .await;
}

async fn save(app: &TestApp, admin: &str, rules: JsonValue) -> (StatusCode, JsonValue) {
    app.request(Method::PUT, "/api/admin/retention", admin, Some(rules))
        .await
}

/// Asks for a photo and a name.
async fn badge_service(app: &TestApp, kind: ServiceKind) -> ServiceCatalogItem {
    let field = |key: &str, input_type, file| FormField {
        field_key: key.into(),
        label: key.into(),
        input_type,
        required: true,
        help_text: None,
        options: vec![],
        show_if: None,
        file,
        child_service: None,
        queue: None,
    };
    let step = Step {
        id: "form".into(),
        label: "Badge".into(),
        kind: StepKind::Group {
            fields: vec![
                field("photo", InputType::File, Some(FileConstraints::default())),
                field("name", InputType::Text, None),
            ],
            next: "submit".into(),
        },
    };
    app.item_with_workflow(kind, vec![step], None).await
}

/// Starts a request and attaches a photo to it.
async fn start(app: &TestApp, item: &ServiceCatalogItem, token: &str) -> (Uuid, JsonValue) {
    let body = Some(json!({ "catalog_item_id": item.id }));
    let (status, started) = app
        .request(Method::POST, "/api/instances", token, body)
        .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let id: Uuid = started["id"].as_str().unwrap().parse().unwrap();
    let uri = format!("/api/instances/{id}/uploads/photo");
    let (status, file) = app.raw(&uri, token, "me.png", PNG.to_vec()).await;
    assert_eq!(status, StatusCode::OK, "{file}");
    (id, file)
}

async fn badge_request(app: &TestApp, item: &ServiceCatalogItem, token: &str) -> Uuid {
    let (id, file) = start(app, item, token).await;
    let answers = json!({ "values": { "photo": file, "name": "Secret Name" } });
    let uri = format!("/api/instances/{id}/answers");
    let (status, body) = app.request(Method::POST, &uri, token, Some(answers)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    id
}

async fn purged(app: &TestApp, id: Uuid) -> bool {
    servcat_db::repositories::instances::get_by_id(app.pool(), id)
        .await
        .unwrap()
        .unwrap()
        .purged_at
        .is_some()
}

/// Whether `text` is anywhere in the tables that hold what people wrote.
async fn stored_anywhere(app: &TestApp, text: &str) -> bool {
    for (table, columns) in [
        ("workflow_instances", "answers_json, self_help_json"),
        ("tickets", "rendered_payload_json, last_error, status_error"),
        ("request_events", "body, push_error"),
        ("pending_approvals", "comment"),
        ("instance_approval_steps", "comment"),
        ("intake_uploads", "original_filename"),
    ] {
        let found: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {table} WHERE CONCAT_WS(' ', {columns}) LIKE ?"
        ))
        .bind(format!("%{text}%"))
        .fetch_one(app.pool())
        .await
        .unwrap();
        if found > 0 {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn an_old_request_is_cleared_down_to_a_stub() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, token) = app.user(Role::Requester).await;
    let item = badge_service(&app, ServiceKind::Request).await;
    let id = badge_request(&app, &item, &token).await;
    app.deliver().await;
    let uri = format!("/api/instances/{id}/comments");
    let comment = Some(json!({ "comment": "Secret Name again" }));
    let (status, body) = app.request(Method::POST, &uri, &token, comment).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let photos = app.state.uploads_dir.join("intake").join(id.to_string());
    assert!(photos.is_dir() && stored_anywhere(&app, "Secret Name").await);

    // Nothing goes without a rule.
    age(&app, 25).await;
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);

    // Turning one on asks first when it would clear something.
    let rules = json!({ "request": 24 });
    let (status, body) = save(&app, &admin, rules.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.to_string().contains("clear 1 requests"), "{body}");
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);
    let (status, body) = save(&app, &admin, json!({ "request": 24, "confirm": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["due"]["total"], 1);
    assert_eq!(body["rules"]["request"], 24);

    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);
    assert!(!stored_anywhere(&app, "Secret").await);
    assert!(!stored_anywhere(&app, "me.png").await);
    assert!(!photos.exists());

    // What's left, for the requester and for staff.
    let page = get(&app, &format!("/requests/{id}"), &token).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Test service"), "{}", page.body);
    assert!(page.body.contains("hook-1"), "{}", page.body);
    assert!(page.body.contains("were deleted on"), "{}", page.body);
    assert!(!page.body.contains("Add a comment"), "{}", page.body);
    let comment = Some(json!({ "comment": "still there?" }));
    let (status, _) = app.request(Method::POST, &uri, &token, comment).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (_, log) = app
        .request(
            Method::GET,
            "/api/audit-log?action=request.purge",
            &admin,
            None,
        )
        .await;
    let entry = &log["entries"][0];
    assert_eq!(entry["entity_id"], id.to_string(), "{log}");
    assert_eq!(entry["metadata_json"]["files_deleted"], 1, "{log}");
    let report = crate::audit_check::run(&app.state).await.unwrap();
    assert_eq!(report.problem_count, 0);

    app.teardown().await;
}

#[tokio::test]
async fn only_what_a_rule_covers_goes() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, token) = app.user(Role::Requester).await;
    let ordinary = badge_service(&app, ServiceKind::Request).await;
    let urgent = badge_service(&app, ServiceKind::Urgent).await;

    let old_urgent = badge_request(&app, &urgent, &token).await;
    let held = badge_request(&app, &ordinary, &token).await;
    let old = badge_request(&app, &ordinary, &token).await;
    let (draft, _) = start(&app, &ordinary, &token).await;
    app.deliver().await;
    age(&app, 13).await;
    let recent = badge_request(&app, &ordinary, &token).await;
    app.deliver().await;
    app.set_mock(Mock::Down);
    let open = badge_request(&app, &ordinary, &token).await;
    app.deliver().await;
    sql(
        &app,
        "UPDATE workflow_instances SET updated_at = updated_at - INTERVAL 13 MONTH \
         WHERE status = 'submitting'",
    )
    .await;

    let hold = format!("/api/instances/{held}/hold");
    let reason = Some(json!({ "reason": "Lawsuit 12-34" }));
    let (status, _) = app
        .request(Method::PUT, &hold, &token, reason.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = app.request(Method::PUT, &hold, &admin, reason).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The requester isn't told why.
    let uri = format!("/api/instances/{held}");
    let (_, seen) = app.request(Method::GET, &uri, &token, None).await;
    assert!(!seen.to_string().contains("Lawsuit"), "{seen}");
    let page = get(&app, &format!("/requests/{held}"), &token).await;
    assert!(!page.body.contains("Lawsuit"), "{}", page.body);

    let (status, body) = save(&app, &admin, json!({ "request": 12, "confirm": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["held"][0]["hold_reason"], "Lawsuit 12-34");
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);
    assert!(purged(&app, old).await);
    for kept in [old_urgent, held, draft, recent, open] {
        assert!(!purged(&app, kept).await);
    }

    // Leaving a rule out turns it off.
    let rules = json!({ "unsubmitted": 1, "confirm": true });
    let (_, body) = save(&app, &admin, rules).await;
    assert_eq!(body["rules"]["request"], JsonValue::Null, "{body}");
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);
    assert!(purged(&app, draft).await);
    assert_eq!(app.instance_status(draft).await, "cancelled");

    // Once released, it goes like any other.
    let (status, _) = app.request(Method::DELETE, &hold, &admin, None).await;
    assert_eq!(status, StatusCode::OK);
    save(&app, &admin, json!({ "request": 12, "confirm": true })).await;
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);
    assert!(purged(&app, held).await);
    let reason = Some(json!({ "reason": "Too late" }));
    let (status, _) = app.request(Method::PUT, &hold, &admin, reason).await;
    assert_eq!(status, StatusCode::CONFLICT);

    app.teardown().await;
}

#[tokio::test]
async fn approvers_words_and_undelivered_tickets_go_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let org = org(&app).await;
    let (_, admin) = app.user(Role::Admin).await;
    let item = device_service(&app, &["manager"]).await;
    let (status, sent) = submit(&app, &item, &org.requester.1).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let approval = inbox(&app, &org.manager.1).await.remove(0);
    let (status, _) = decide(
        &app,
        approval["id"].as_str().unwrap(),
        &org.manager.1,
        "reject",
        Some("Secret reason"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.set_mock(Mock::Refuses);
    let failing = badge_service(&app, ServiceKind::Request).await;
    let failed = badge_request(&app, &failing, &org.requester.1).await;
    app.deliver().await;
    assert_eq!(app.instance_status(failed).await, "failed");
    assert!(stored_anywhere(&app, "Secret reason").await);

    age(&app, 3).await;
    save(&app, &admin, json!({ "request": 2, "confirm": true })).await;
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 2);
    assert!(!stored_anywhere(&app, "Secret").await);
    // It isn't on the list of tickets to sort out any more.
    let page = get(&app, "/admin/dispatch", &admin).await;
    assert!(!page.body.contains(&failed.to_string()), "{}", page.body);

    app.teardown().await;
}

#[tokio::test]
async fn files_that_wont_delete_keep_the_request_due() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, token) = app.user(Role::Requester).await;
    let item = badge_service(&app, ServiceKind::Request).await;
    let id = badge_request(&app, &item, &token).await;
    app.deliver().await;
    age(&app, 3).await;
    save(&app, &admin, json!({ "request": 2, "confirm": true })).await;

    // Something that isn't a folder can't be deleted as one.
    let dir = app.state.uploads_dir.join("intake").join(id.to_string());
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "in the way").unwrap();
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);
    assert!(!purged(&app, id).await && stored_anywhere(&app, "Secret Name").await);

    std::fs::remove_file(&dir).unwrap();
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);
    assert!(purged(&app, id).await);

    app.teardown().await;
}

#[tokio::test]
async fn the_page_asks_before_clearing_anything() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, token) = app.user(Role::Requester).await;
    let item = badge_service(&app, ServiceKind::Request).await;
    let id = badge_request(&app, &item, &token).await;
    app.deliver().await;
    age(&app, 40).await;

    assert_eq!(
        get(&app, "/admin/retention", &token).await.status,
        StatusCode::FORBIDDEN
    );
    let fields = [("request", "36"), ("urgent", ""), ("unsubmitted", "120")];
    let page = post(&app, "/admin/retention", &admin, &fields).await;
    assert!(page.body.contains("Not saved yet"), "{}", page.body);
    assert!(page.body.contains("1 request would"), "{}", page.body);
    assert!(page.body.contains("value=\"36\""), "{}", page.body);
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);

    let mut bad = fields;
    bad[0].1 = "0";
    let page = post(&app, "/admin/retention", &admin, &bad).await;
    assert!(page.body.contains("between 1 and"), "{}", page.body);

    let confirmed = [fields.as_slice(), &[("confirm", "1")]].concat();
    let page = post(&app, "/admin/retention", &admin, &confirmed).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);

    // Changed their mind about this one.
    let hold = format!("/requests/{id}/hold");
    let page = post(&app, &hold, &admin, &[("reason", "Audit")]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 0);
    let page = get(&app, "/admin/retention", &admin).await;
    assert!(page.body.contains("Audit"), "{}", page.body);
    post(&app, &hold, &admin, &[]).await;
    assert_eq!(retention::run_once(&app.state).await.unwrap(), 1);

    app.teardown().await;
}
