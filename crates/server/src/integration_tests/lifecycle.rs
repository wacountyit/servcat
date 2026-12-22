//! Life after submission: a request following its ticket, being withdrawn,
//! being talked about, the emails along the way, and the staff list.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{instances, tickets};
use servcat_model::{
    DispatchStatus, FieldMapping, Role, ServiceCatalogItem, ServiceKind, TargetSystem, Ticket,
};
use uuid::Uuid;

use super::{
    approval_chains::{decide, device_service, inbox, org, submit},
    harness::{Mock, TestApp},
    web_flows::{Page, form, web},
};

fn id_of(instance: &JsonValue) -> Uuid {
    instance["id"].as_str().unwrap().parse().unwrap()
}

/// A service with no questions or approvals, whose ticket goes to `target`.
async fn service(app: &TestApp, target: TargetSystem) -> ServiceCatalogItem {
    let mapping = FieldMapping([("summary".to_string(), "x".to_string())].into());
    app.item_with_workflow(ServiceKind::Request, vec![], Some((target, mapping)))
        .await
}

async fn request(app: &TestApp, item: &ServiceCatalogItem, token: &str) -> Uuid {
    let (status, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    id_of(&instance)
}

pub async fn ticket(app: &TestApp, id: Uuid) -> Ticket {
    tickets::get_by_instance_id(app.pool(), id)
        .await
        .unwrap()
        .unwrap()
}

async fn sql(app: &TestApp, query: &str) {
    sqlx::query(query).execute(app.pool()).await.unwrap();
}

/// Checks every ticket being followed, as if each had come due.
pub async fn sync(app: &TestApp) {
    sql(
        app,
        "UPDATE tickets SET next_status_check_at = CURRENT_TIMESTAMP WHERE next_status_check_at IS NOT NULL",
    )
    .await;
    crate::status_sync::run_once(&app.state).await.unwrap();
}

/// The subjects of the update emails sent to `email` since last asked.
async fn mail(app: &TestApp, email: &str) -> Vec<String> {
    crate::request_mail::run_once(&app.state).await.unwrap();
    let mut sent = app.notifications.0.lock().unwrap();
    let prefix = format!("update:{email}:");
    let (mine, rest) = sent
        .drain(..)
        .partition(|n: &String| n.starts_with(&prefix));
    *sent = rest;
    mine.into_iter().map(|n| n[prefix.len()..].into()).collect()
}

pub async fn get(app: &TestApp, uri: &str, token: &str) -> Page {
    web(app, Method::GET, uri, token, None, vec![]).await
}

pub async fn post(app: &TestApp, uri: &str, token: &str, fields: &[(&str, &str)]) -> Page {
    let fields: Vec<_> = fields.iter().map(|(k, v)| (*k, v.to_string())).collect();
    let content_type = Some("application/x-www-form-urlencoded");
    web(app, Method::POST, uri, token, content_type, form(&fields)).await
}

async fn withdraw(app: &TestApp, id: Uuid, token: &str) -> (StatusCode, JsonValue) {
    app.request(
        Method::POST,
        &format!("/api/instances/{id}/withdraw"),
        token,
        Some(json!({ "reason": "Found one" })),
    )
    .await
}

async fn kinds(app: &TestApp, id: Uuid, token: &str) -> Vec<String> {
    let (status, events) = app
        .request(
            Method::GET,
            &format!("/api/instances/{id}/timeline"),
            token,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{events}");
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

fn jira(app: &TestApp, category: &str, name: &str) {
    app.answers.lock().unwrap().insert(
        "/rest/api/3/issue/IT-1".into(),
        (
            200,
            json!({ "key": "IT-1", "fields": {
                "status": { "name": name, "statusCategory": { "key": category } },
                "updated": (chrono::Utc::now() - chrono::Duration::hours(2))
                    .format("%Y-%m-%dT%H:%M:%S.000+0000").to_string(),
            }}),
        ),
    );
}

#[tokio::test]
async fn a_request_follows_its_ticket_until_it_is_closed() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = service(&app, TargetSystem::Jira).await;
    let (user, token) = app.user(Role::Requester).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "submitted");
    assert_eq!(
        mail(&app, &user.email).await,
        ["Request received: Test service", "With IT: Test service"]
    );

    // Not due for a check yet.
    jira(&app, "indeterminate", "Waiting for parts");
    crate::status_sync::run_once(&app.state).await.unwrap();
    assert_eq!(app.instance_status(id).await, "submitted");

    sync(&app).await;
    assert_eq!(app.instance_status(id).await, "in_progress_it");
    let t = ticket(&app, id).await;
    assert!(t.next_status_check_at.unwrap() > chrono::Utc::now());
    // The activity here is more recent than Jira's own last change.
    sql(
        &app,
        "UPDATE request_events SET created_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 1 DAY)",
    )
    .await;
    let page = get(&app, &format!("/requests/{id}"), &token).await;
    let text = page.body.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(text.contains("IT is working on it"), "{text}");
    assert!(
        text.contains(">IT-1</a> (Waiting for parts), last updated 2 hours ago"),
        "{text}"
    );
    assert!(mail(&app, &user.email).await.is_empty());

    for (category, name, status, emails) in [
        ("done", "Done", "resolved", vec!["Resolved: Test service"]),
        ("done", "Closed", "closed", vec![]),
        ("indeterminate", "Reopened", "in_progress_it", vec![]),
        ("new", "To Do", "submitted", vec![]),
        ("done", "Closed", "closed", vec!["Closed: Test service"]),
    ] {
        jira(&app, category, name);
        sync(&app).await;
        sync(&app).await;
        assert_eq!(app.instance_status(id).await, status, "{name}");
        let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
        assert_eq!(instance.completed_at.is_none(), instance.status.is_open());
        assert_eq!(mail(&app, &user.email).await, emails, "{name}");
    }
    assert_eq!(
        kinds(&app, id, &token).await,
        [
            "submitted",
            "ticket_created",
            "it_status",
            "resolved",
            "closed",
            "reopened",
            "it_status",
            "closed"
        ]
    );
    app.teardown().await;
}

#[tokio::test]
async fn glpi_and_freshservice_are_followed_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, token) = app.user(Role::Requester).await;
    let glpi = service(&app, TargetSystem::Glpi).await;
    let glpi = request(&app, &glpi, &token).await;
    let fresh = service(&app, TargetSystem::Freshservice).await;
    let fresh = request(&app, &fresh, &token).await;
    app.deliver().await;
    for (code, fresh_code, status) in [
        (1, 2, "submitted"),
        (4, 3, "in_progress_it"),
        (5, 4, "resolved"),
        (6, 5, "closed"),
    ] {
        {
            let mut answers = app.answers.lock().unwrap();
            answers.insert(
                "/apirest.php/Ticket/5".into(),
                (200, json!({ "id": 5, "status": code, "is_deleted": 0 })),
            );
            answers.insert(
                "/api/v2/tickets/7".into(),
                (
                    200,
                    json!({ "ticket": { "status": fresh_code, "updated_at": chrono::Utc::now() } }),
                ),
            );
        }
        sync(&app).await;
        assert_eq!(app.instance_status(glpi).await, status);
        assert_eq!(app.instance_status(fresh).await, status);
    }
    app.teardown().await;
}

#[tokio::test]
async fn a_status_that_cannot_be_read_changes_nothing_and_is_retried() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = service(&app, TargetSystem::Jira).await;
    let (_, token) = app.user(Role::Requester).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    jira(&app, "indeterminate", "Doing");
    sync(&app).await;

    app.set_mock(Mock::Down);
    sync(&app).await;
    sync(&app).await;
    let t = ticket(&app, id).await;
    assert_eq!(t.status_failures, 2);
    assert!(t.status_error.is_some() && t.next_status_check_at.is_some());
    app.set_mock(Mock::Up);
    app.answers
        .lock()
        .unwrap()
        .insert("/rest/api/3/issue/IT-1".into(), (404, json!({})));
    sync(&app).await;
    let error = ticket(&app, id).await.status_error.unwrap();
    assert!(error.contains("isn't in the ticketing system"), "{error}");
    assert_eq!(app.instance_status(id).await, "in_progress_it");

    jira(&app, "done", "Done");
    sync(&app).await;
    let t = ticket(&app, id).await;
    assert_eq!((t.status_failures, t.status_error), (0, None));
    assert_eq!(app.instance_status(id).await, "resolved");
    app.teardown().await;
}

pub async fn hook(
    app: &TestApp,
    target: &str,
    header: Option<(&str, String)>,
    body: &str,
) -> StatusCode {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/hooks/{target}"));
    if let Some((name, value)) = header {
        builder = builder.header(name, value);
    }
    let request = builder.body(Body::from(body.to_string())).unwrap();
    app.send(request).await.0
}

pub fn signed(secret: &str, body: &str) -> Option<(&'static str, String)> {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    Some(("x-hub-signature", format!("sha256={signature}")))
}

#[tokio::test]
async fn a_webhook_makes_the_check_happen_now_but_only_if_trusted() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, token) = app.user(Role::Requester).await;
    let item = service(&app, TargetSystem::Jira).await;
    let id = request(&app, &item, &token).await;
    let fresh = service(&app, TargetSystem::Freshservice).await;
    let fresh = request(&app, &fresh, &token).await;
    app.deliver().await;
    jira(&app, "done", "Done");
    app.answers.lock().unwrap().insert(
        "/api/v2/tickets/7".into(),
        (200, json!({ "ticket": { "status": 4 } })),
    );

    let body = json!({ "issue": { "key": "IT-1" } }).to_string();
    let bearer = |token: &str| Some(("authorization", format!("Bearer {token}")));
    for (target, header, expected) in [
        ("jira", None, StatusCode::UNAUTHORIZED),
        (
            "jira",
            signed("wrong-hook-secret", &body),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "jira",
            signed("jira-hook-secret", "{}"),
            StatusCode::UNAUTHORIZED,
        ),
        // Jira can sign, so a bare secret isn't accepted from it.
        ("jira", bearer("jira-hook-secret"), StatusCode::UNAUTHORIZED),
        (
            "freshservice",
            bearer("jira-hook-secret"),
            StatusCode::UNAUTHORIZED,
        ),
        // Not set up.
        (
            "webhook",
            signed("jira-hook-secret", &body),
            StatusCode::NOT_FOUND,
        ),
        (
            "glpi",
            signed("jira-hook-secret", &body),
            StatusCode::NOT_FOUND,
        ),
        ("nope", None, StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            hook(&app, target, header, &body).await,
            expected,
            "{target}"
        );
    }
    crate::status_sync::run_once(&app.state).await.unwrap();
    assert_eq!(app.instance_status(id).await, "submitted");

    let sent = hook(&app, "jira", signed("jira-hook-secret", &body), &body).await;
    assert_eq!(sent, StatusCode::OK);
    let body = json!({ "ticket_id": "#INC-7" }).to_string();
    let header = bearer("freshservice-hook-secret");
    assert_eq!(
        hook(&app, "freshservice", header, &body).await,
        StatusCode::OK
    );
    crate::status_sync::run_once(&app.state).await.unwrap();
    assert_eq!(app.instance_status(id).await, "resolved");
    assert_eq!(app.instance_status(fresh).await, "resolved");

    // Tickets that aren't ours are nothing to complain about.
    let other = json!({ "issue": { "key": "HR-9" } }).to_string();
    let sent = hook(&app, "jira", signed("jira-hook-secret", &other), &other).await;
    assert_eq!(sent, StatusCode::OK);
    app.teardown().await;
}

/// A webhook that arrives while a check is running mustn't be lost to it.
#[tokio::test]
async fn a_webhook_during_a_check_causes_another() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = service(&app, TargetSystem::Jira).await;
    let (_, token) = app.user(Role::Requester).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    sql(
        &app,
        "UPDATE tickets SET next_status_check_at = CURRENT_TIMESTAMP",
    )
    .await;
    let t = ticket(&app, id).await;
    let claim = |id| tickets::claim_status_check(app.pool(), id, 120);
    let lease = claim(t.id).await.unwrap().unwrap();
    assert!(claim(t.id).await.unwrap().is_none(), "already taken");
    tickets::request_status_check(app.pool(), TargetSystem::Jira, None, "IT-1")
        .await
        .unwrap();
    tickets::finish_status_check(app.pool(), t.id, lease, Some(3600), None)
        .await
        .unwrap();
    let due = tickets::list_due_status_checks(app.pool(), 10)
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    app.teardown().await;
}

#[tokio::test]
async fn a_webhook_receiver_reports_status_itself() {
    let Some(mut app) = TestApp::setup().await else {
        return;
    };
    const SECRET: &str = "receiver-secret-1";
    app.reconfigure(|c| c.connectors.webhook_hook_secret = Some(SECRET.into()));
    let (_, token) = app.user(Role::Requester).await;
    let item = service(&app, TargetSystem::Webhook).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "submitted");

    let reference = ticket(&app, id).await.reference();
    let report = |status: &str, minutes_ago: i64| {
        let at = chrono::Utc::now() - chrono::Duration::minutes(minutes_ago);
        json!({ "reference": reference, "status": status, "status_name": "Ordered", "updated_at": at })
            .to_string()
    };
    let started = report("in_progress", 30);
    let send = async |body: &str| hook(&app, "webhook", signed(SECRET, body), body).await;
    assert_eq!(
        hook(&app, "webhook", None, &started).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(send(&started).await, StatusCode::OK);
    assert_eq!(app.instance_status(id).await, "in_progress_it");
    assert_eq!(send(&report("resolved", 10)).await, StatusCode::OK);
    assert_eq!(app.instance_status(id).await, "resolved");
    // Replayed, and late.
    assert_eq!(send(&started).await, StatusCode::OK);
    assert_eq!(send(&report("submitted", 20)).await, StatusCode::OK);
    assert_eq!(app.instance_status(id).await, "resolved");

    let undated = json!({ "reference": reference, "status": "closed" }).to_string();
    for bad in [undated, report("closed", -60), report("exploded", 0)] {
        assert_eq!(send(&bad).await, StatusCode::BAD_REQUEST, "{bad}");
    }
    let by_id =
        json!({ "ticket_id": "hook-1", "status": "closed", "updated_at": chrono::Utc::now() })
            .to_string();
    assert_eq!(send(&by_id).await, StatusCode::OK);
    assert_eq!(app.instance_status(id).await, "closed");
    app.teardown().await;
}

#[tokio::test]
async fn withdrawing_before_it_reaches_it_stops_everything() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager", "department_head"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let id = id_of(&instance);
    let approval = inbox(&app, &o.manager.1).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // The manager can see it, but it isn't theirs to withdraw.
    assert_eq!(
        withdraw(&app, id, &o.manager.1).await.0,
        StatusCode::FORBIDDEN
    );
    let page = get(&app, &format!("/requests/{id}"), &o.manager.1).await;
    assert!(!page.body.contains("Withdraw this request"));
    let page = get(&app, &format!("/requests/{id}"), &o.requester.1).await;
    assert!(page.body.contains("Withdraw this request"));

    let uri = format!("/requests/{id}/withdraw");
    let page = post(&app, &uri, &o.requester.1, &[("reason", "")]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert_eq!(app.instance_status(id).await, "cancelled");
    assert!(inbox(&app, &o.manager.1).await.is_empty());
    let (status, _) = decide(&app, &approval, &o.manager.1, "approve", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = withdraw(&app, id, &o.requester.1).await;
    assert_eq!(status, StatusCode::CONFLICT);
    app.deliver().await;
    assert!(app.dispatched().is_empty());
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'request.withdraw'")
            .fetch_one(app.pool())
            .await
            .unwrap();
    assert_eq!(audited, 1);

    // Queued, with the ticketing system down.
    let item = service(&app, TargetSystem::Jira).await;
    let (_, token) = app.user(Role::Requester).await;
    let id = request(&app, &item, &token).await;
    app.set_mock(Mock::Down);
    app.deliver().await;
    // A 503 leaves it unclear whether the ticket got through.
    let (status, body) = withdraw(&app, id, &token).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    sql(&app, "UPDATE tickets SET maybe_delivered = FALSE").await;
    assert_eq!(withdraw(&app, id, &token).await.0, StatusCode::OK);
    app.set_mock(Mock::Up);
    app.skip_retry_delay().await;
    app.deliver().await;
    assert!(app.dispatched().is_empty());
    assert_eq!(
        ticket(&app, id).await.dispatch_status,
        DispatchStatus::Cancelled
    );
    assert_eq!(app.instance_status(id).await, "cancelled");
    let page = get(&app, &format!("/requests/{id}"), &token).await;
    assert_eq!(page.status, StatusCode::OK);
    app.teardown().await;
}

/// The approver's click and the withdrawal land together.
#[tokio::test]
async fn an_approval_that_loses_to_a_withdrawal_moves_nothing() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager", "department_head"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let approval = inbox(&app, &o.manager.1).await[0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let decided = servcat_approvals::decide(
        app.pool(),
        approval,
        o.manager.0.id,
        servcat_model::ApprovalDecision::Approve,
        None,
    )
    .await
    .unwrap();
    withdraw(&app, id_of(&instance), &o.requester.1).await;
    let deps = crate::orchestrator::Deps::from_state(&app.state);
    let result = crate::orchestrator::resume_after_approval(&deps, &decided, None).await;
    assert!(matches!(result, Err(crate::error::ApiError::Conflict(_))));
    assert_eq!(app.instance_status(id_of(&instance)).await, "cancelled");
    assert!(inbox(&app, &o.head.1).await.is_empty());
    app.teardown().await;
}

#[tokio::test]
async fn withdrawing_after_it_reaches_it_tells_them_on_the_ticket() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (user, token) = app.user(Role::Requester).await;
    let item = service(&app, TargetSystem::Jira).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    mail(&app, &user.email).await;
    // An admin can withdraw it too, and then the requester is told.
    let (status, body) = withdraw(&app, id, &admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        mail(&app, &user.email).await,
        ["Request withdrawn: Test service"]
    );
    app.deliver().await;
    app.deliver().await;
    let comments: Vec<_> = app
        .dispatched()
        .into_iter()
        .filter(|(p, _)| p == "/rest/api/3/issue/IT-1/comment")
        .collect();
    assert_eq!(comments.len(), 1);
    let text = comments[0].1["body"].to_string();
    assert!(
        text.contains("withdrew this request") && text.contains("Reason: Found one"),
        "{text}"
    );

    // IT closing the ticket afterwards doesn't un-withdraw it.
    jira(&app, "done", "Done");
    tickets::request_status_check(app.pool(), TargetSystem::Jira, None, "IT-1")
        .await
        .unwrap();
    crate::status_sync::run_once(&app.state).await.unwrap();
    assert_eq!(app.instance_status(id).await, "cancelled");
    assert!(mail(&app, &user.email).await.is_empty());

    // If IT can't be told, an admin is asked to do it.
    let (boss, _) = app.user(Role::Admin).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    withdraw(&app, id, &token).await;
    app.set_mock(Mock::Refuses);
    app.deliver().await;
    assert_eq!(
        mail(&app, &boss.email).await,
        ["ServCat: tell IT that IT-1 was withdrawn"]
    );
    app.set_mock(Mock::Up);

    // A plain webhook takes no comments, so there it's refused.
    let mut app = app;
    app.reconfigure(|c| c.connectors.webhook_hook_secret = Some("receiver-secret-1".into()));
    let item = service(&app, TargetSystem::Webhook).await;
    let id = request(&app, &item, &token).await;
    app.deliver().await;
    let (status, body) = withdraw(&app, id, &token).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("Please contact"));
    let page = get(&app, &format!("/requests/{id}"), &token).await;
    assert!(!page.body.contains("Withdraw this request"));
    app.teardown().await;
}

#[tokio::test]
async fn asking_for_more_information_holds_the_approval_until_answered() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager"]).await;
    let (_, instance) = submit(&app, &item, &o.requester.1).await;
    let id = id_of(&instance);
    let approval = inbox(&app, &o.manager.1).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    mail(&app, &o.requester.0.email).await;

    let uri = format!("/approvals/{approval}/decide");
    let ask = |text| [("decision", "request_info"), ("comment", text)];
    let page = post(&app, &uri, &o.manager.1, &ask(" ")).await;
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    let api = format!("/api/approvals/{approval}/request-info");
    for outsider in [&o.requester.1, &o.head.1, &o.admin.1] {
        let body = Some(json!({ "comment": "Hm?" }));
        let (status, _) = app.request(Method::POST, &api, outsider, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let page = post(&app, &uri, &o.manager.1, &ask("Which model?")).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert_eq!(
        mail(&app, &o.requester.0.email).await,
        ["Question about your request: Test service"]
    );

    // On hold: no reminder and no expiry, however long it takes.
    sql(
        &app,
        "UPDATE instance_approval_steps SET activated_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 30 DAY)",
    )
    .await;
    sql(
        &app,
        "UPDATE pending_approvals SET expires_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 1 DAY)",
    )
    .await;
    sql(
        &app,
        "UPDATE workflow_instances SET info_requested_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 29 DAY)",
    )
    .await;
    let deps = crate::orchestrator::Deps::from_state(&app.state);
    assert_eq!(crate::approval_reminders::run_once(&deps).await.unwrap(), 0);
    let expired = async || {
        servcat_db::repositories::approvals::list_expired(app.pool())
            .await
            .unwrap()
            .len()
    };
    assert_eq!(expired().await, 0);

    let page = get(&app, &format!("/requests/{id}"), &o.requester.1).await;
    assert!(page.body.contains("Which model?") && page.body.contains("Send answer"));
    let page = get(&app, "/", &o.requester.1).await;
    assert!(page.body.contains("1 needs your reply"), "{}", page.body);
    let page = get(&app, "/approvals", &o.manager.1).await;
    assert!(page.body.contains("Waiting on requester"));

    // Someone else's comment isn't the answer; the requester's is.
    let comments = format!("/requests/{id}/comments");
    post(&app, &comments, &o.admin.1, &[("comment", "Any news?")]).await;
    let on_hold = async || {
        let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
        instance.info_requested_at.is_some()
    };
    assert!(on_hold().await);
    let page = post(
        &app,
        &comments,
        &o.requester.1,
        &[("comment", "The <small> one")],
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert!(!on_hold().await);
    assert_eq!(
        mail(&app, &o.manager.0.email).await,
        [
            "New comment: Test service",
            "Question answered: Test service"
        ]
    );
    // The time on hold doesn't count against the approver.
    assert_eq!(expired().await, 0);
    assert_eq!(crate::approval_reminders::run_once(&deps).await.unwrap(), 0);
    let page = get(&app, "/approvals", &o.manager.1).await;
    assert!(page.body.contains("The &lt;small&gt; one"), "{}", page.body);

    // Deciding while a question is open settles it.
    post(&app, &uri, &o.manager.1, &ask("What colour?")).await;
    let (status, done) = decide(&app, &approval, &o.manager.1, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert!(!on_hold().await);
    assert_eq!(
        kinds(&app, id, &o.requester.1).await,
        [
            "submitted",
            "info_requested",
            "comment",
            "info_provided",
            "info_requested",
            "step_approved",
            "approved"
        ]
    );
    app.teardown().await;
}

#[tokio::test]
async fn comments_reach_the_people_involved_and_the_ticket() {
    let Some(mut app) = TestApp::setup().await else {
        return;
    };
    let (user, token) = app.user(Role::Requester).await;
    let (agent, agent_token) = app.user(Role::Agent).await;
    let (_, stranger) = app.user(Role::Requester).await;
    let item = service(&app, TargetSystem::Glpi).await;
    let id = request(&app, &item, &token).await;
    let uri = format!("/api/instances/{id}/comments");
    let say = async |app: &TestApp, token: &str, text: &str| {
        let body = Some(json!({ "comment": text }));
        app.request(Method::POST, &uri, token, body).await.0
    };
    assert_eq!(say(&app, &stranger, "Hi").await, StatusCode::FORBIDDEN);
    let too_long = "x".repeat(5001);
    for bad in ["  ", &too_long] {
        assert_eq!(
            say(&app, &token, bad).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    // Written before there's a ticket to add it to, during an outage.
    assert_eq!(say(&app, &token, "Second <floor>").await, StatusCode::OK);
    app.set_mock(Mock::Down);
    app.deliver().await;
    app.set_mock(Mock::Up);
    app.skip_retry_delay().await;
    app.deliver().await;
    let on_ticket = |app: &TestApp| -> Vec<String> {
        app.dispatched()
            .iter()
            .filter(|(p, _)| p == "/apirest.php/ITILFollowup")
            .map(|(_, b)| b["input"]["content"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        on_ticket(&app),
        ["Test User wrote in ServCat:<br>Second &lt;floor&gt;"]
    );

    mail(&app, &user.email).await;
    assert_eq!(say(&app, &agent_token, "On my way").await, StatusCode::OK);
    assert_eq!(mail(&app, &user.email).await, ["New comment: Test service"]);
    assert_eq!(say(&app, &token, "Thanks").await, StatusCode::OK);
    assert_eq!(
        mail(&app, &agent.email).await,
        ["New comment: Test service"]
    );
    assert!(mail(&app, &user.email).await.is_empty(), "not their own");
    app.set_mock(Mock::Down);
    app.deliver().await;
    assert_eq!(on_ticket(&app).len(), 1);
    app.set_mock(Mock::Up);
    app.deliver().await;
    assert_eq!(on_ticket(&app).len(), 1, "not due yet");
    sql(
        &app,
        "UPDATE request_events SET next_push_at = CURRENT_TIMESTAMP",
    )
    .await;
    app.deliver().await;
    app.deliver().await;
    assert_eq!(on_ticket(&app).len(), 3);

    app.reconfigure(|c| c.send_comments_to_tickets = false);
    assert_eq!(say(&app, &token, "Just us").await, StatusCode::OK);
    app.deliver().await;
    assert_eq!(on_ticket(&app).len(), 3);
    app.teardown().await;
}

#[tokio::test]
async fn a_request_still_being_filled_in_takes_no_comments() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = device_service(&app, &[]).await;
    let (_, token) = app.user(Role::Requester).await;
    let id = request(&app, &item, &token).await;
    let uri = format!("/api/instances/{id}/comments");
    let body = Some(json!({ "comment": "Hi" }));
    assert_eq!(
        app.request(Method::POST, &uri, &token, body).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(withdraw(&app, id, &token).await.0, StatusCode::OK);
    app.teardown().await;
}

#[tokio::test]
async fn people_choose_which_emails_they_get() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let (user, token) = &o.requester;
    let item = device_service(&app, &["manager"]).await;
    let run = async || {
        let (_, instance) = submit(&app, &item, token).await;
        let pending = inbox(&app, &o.manager.1).await;
        let approval = pending[0]["id"].as_str().unwrap();
        decide(&app, approval, &o.manager.1, "approve", None).await;
        app.deliver().await;
        (id_of(&instance), mail(&app, &user.email).await)
    };
    let (_, emails) = run().await;
    assert_eq!(
        emails,
        [
            "Request received: Test service",
            "Request approved: Test service",
            "With IT: Test service"
        ]
    );

    let page = get(&app, "/account/notifications", token).await;
    assert_eq!(page.body.matches("checked>").count(), 5, "{}", page.body);
    let page = post(
        &app,
        "/account/notifications",
        token,
        &[("email", "ticket_created"), ("email", "resolved")],
    )
    .await;
    let page = get(&app, &page.location.unwrap(), token).await;
    assert!(page.body.contains("Saved.") && page.body.matches("checked>").count() == 2);
    assert_eq!(run().await.1, ["With IT: Test service"]);

    let uri = "/api/users/me/notifications";
    let off = Some(json!({ "ticket_created": false, "submitted": true }));
    let (status, prefs) = app.request(Method::PUT, uri, token, off).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        prefs,
        json!({ "submitted": true, "approved": false, "ticket_created": false,
                "resolved": true, "comment": false })
    );
    assert_eq!(run().await.1, ["Request received: Test service"]);
    app.teardown().await;
}

#[tokio::test]
async fn staff_can_find_any_request() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let (_, agent) = app.user(Role::Agent).await;
    let item = device_service(&app, &["manager"]).await;
    let (_, waiting) = submit(&app, &item, &o.requester.1).await;
    let waiting = id_of(&waiting);
    let jira_item = service(&app, TargetSystem::Jira).await;
    let (_, other) = app.user_with(&[], None, None, "Under_score").await;
    let sent = request(&app, &jira_item, &other).await;
    app.deliver().await;
    let draft = request(&app, &item, &o.requester.1).await;
    sql(
        &app,
        "UPDATE request_events SET created_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 9 DAY)",
    )
    .await;
    sqlx::query(
        "UPDATE workflow_instances SET updated_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 9 DAY), \
         submitted_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 9 DAY) WHERE id = ?",
    )
    .bind(waiting)
    .execute(app.pool())
    .await
    .unwrap();

    let search = async |query: &str| -> Vec<Uuid> {
        let uri = format!("/api/staff/requests?{query}");
        let (status, body) = app.request(Method::GET, &uri, &agent, None).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        let found: Vec<Uuid> = body["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(id_of)
            .collect();
        assert_eq!(body["total"], found.len(), "{query}");
        let page = get(&app, &format!("/staff/requests?{query}"), &agent).await;
        assert_eq!(page.status, StatusCode::OK, "{query}");
        for id in &found {
            assert!(page.body.contains(&id.to_string()), "{query}");
        }
        found
    };
    let today = chrono::Utc::now().format("%Y-%m-%d");
    let long_ago = "2020-01-01";
    for (query, expected) in [
        ("".to_string(), vec![sent, waiting]),
        ("state=open&q=".into(), vec![sent, waiting]),
        ("state=in_progress".into(), vec![draft]),
        ("state=awaiting_approval".into(), vec![waiting]),
        ("state=finished".into(), vec![]),
        ("q=rae+req".into(), vec![waiting]),
        ("q=it-1".into(), vec![sent]),
        ("q=r_s".into(), vec![sent]),
        ("q=%25%25".into(), vec![]),
        (format!("q={sent}"), vec![sent]),
        (format!("department={}", o.ops.id), vec![waiting]),
        (format!("item={}", jira_item.id), vec![sent]),
        ("stuck=8".into(), vec![waiting]),
        ("stuck=10".into(), vec![]),
        (format!("to={long_ago}"), vec![]),
        (format!("from={long_ago}&to={today}"), vec![sent, waiting]),
    ] {
        assert_eq!(search(&query).await, expected, "{query}");
    }
    for bad in ["state=sideways", "stuck=x", "item=x", "from=yesterday"] {
        let uri = format!("/api/staff/requests?{bad}");
        let (status, _) = app.request(Method::GET, &uri, &agent, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let uri = "/api/staff/requests?page_size=1&page=2";
    let (_, page) = app.request(Method::GET, uri, &agent, None).await;
    assert_eq!(id_of(&page["requests"][0]), waiting);
    assert_eq!(page["total"], 2);

    // Being an approver doesn't make someone staff.
    for token in [&o.requester.1, &o.manager.1] {
        let page = get(&app, "/staff/requests", token).await;
        assert_eq!(page.status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .request(Method::GET, "/api/staff/requests", token, None)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!get(&app, "/", token).await.body.contains("/staff/requests"));
    }
    // My requests lists only mine, whatever is asked for.
    let page = get(&app, &format!("/requests?q={sent}"), &o.requester.1).await;
    assert!(page.body.contains("Nothing matches"), "{}", page.body);
    let page = get(&app, "/requests", &o.requester.1).await;
    assert!(page.body.contains(&waiting.to_string()) && page.body.contains(&draft.to_string()));
    app.teardown().await;
}

#[tokio::test]
async fn long_lists_come_in_pages() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let o = org(&app).await;
    let item = device_service(&app, &["manager"]).await;
    for _ in 0..26 {
        submit(&app, &item, &o.requester.1).await;
    }
    let links = |page: &Page| page.body.matches("<td><a href=\"/requests/").count();
    let first = get(&app, "/requests?state=open", &o.requester.1).await;
    assert!(
        first.body.contains("/requests?state=open&#38;page=2")
            || first.body.contains("/requests?state=open&amp;page=2"),
        "{}",
        first.body
    );
    assert_eq!(links(&first), 25);
    let second = get(&app, "/requests?state=open&page=2", &o.requester.1).await;
    assert_eq!(links(&second), 1);

    let cards = |page: &Page| {
        page.body
            .matches("<section class=\"card approval-card\"")
            .count()
    };
    let first = get(&app, "/approvals", &o.manager.1).await;
    let last = get(&app, "/approvals?page=2", &o.manager.1).await;
    assert_eq!((cards(&first), cards(&last)), (20, 6));
    // An error on the second page is shown there, not lost.
    let approval = inbox(&app, &o.manager.1).await[25]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let uri = format!("/approvals/{approval}/decide");
    let page = post(&app, &uri, &o.manager.1, &[("decision", "reject")]).await;
    assert!(page.body.contains("Please give a reason"), "{}", page.body);
    app.teardown().await;
}

/// Going back a version and forward again keeps every request usable.
#[tokio::test]
async fn the_migration_can_be_undone_and_redone() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, token) = app.user(Role::Requester).await;
    let item = service(&app, TargetSystem::Jira).await;
    let followed = request(&app, &item, &token).await;
    app.deliver().await;
    let withdrawn = request(&app, &item, &token).await;
    withdraw(&app, withdrawn, &token).await;

    servcat_db::MIGRATOR.undo(app.pool(), 22).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM workflow_instances WHERE id = ?")
        .bind(followed)
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(status, "completed");
    servcat_db::MIGRATOR.run(app.pool()).await.unwrap();
    for id in [followed, withdrawn] {
        let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
        assert_eq!(instance.submitted_at, Some(instance.created_at));
        let page = get(&app, &format!("/requests/{id}"), &token).await;
        assert_eq!(page.status, StatusCode::OK);
    }
    // Not suddenly followed again, with emails about old news.
    assert!(ticket(&app, followed).await.next_status_check_at.is_none());
    app.teardown().await;
}
