//! The ticket outbox: nothing lost, nothing duplicated, and nobody but an
//! admin bothered when the ticketing system misbehaves.

use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_db::repositories::{instances, tickets, workflow_definitions};
use servcat_model::{DispatchStatus, FieldMapping, Role, ServiceKind, TargetSystem, Ticket};
use uuid::Uuid;

use super::{
    harness::{Mock, TestApp},
    web_flows::{Page, form, web},
};

fn mapping(pairs: &[(&str, &str)]) -> FieldMapping {
    FieldMapping(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

/// Submits a request with no questions, whose ticket goes to `target`.
async fn submit(app: &TestApp, target: TargetSystem, map: FieldMapping) -> (Uuid, String) {
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], Some((target, map)))
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let (status, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    (instance["id"].as_str().unwrap().parse().unwrap(), token)
}

async fn ticket(app: &TestApp, instance_id: Uuid) -> Ticket {
    tickets::get_by_instance_id(app.pool(), instance_id)
        .await
        .unwrap()
        .unwrap()
}

fn created(app: &TestApp, path: &str) -> usize {
    app.dispatched().iter().filter(|(p, _)| p == path).count()
}

/// A webhook's receiver can't be asked how its ticket is getting on.
fn once_sent(path: &str) -> &'static str {
    if path == "/hook" {
        "completed"
    } else {
        "submitted"
    }
}

const TARGETS: [(TargetSystem, &str); 4] = [
    (TargetSystem::Jira, "/rest/api/3/issue"),
    (TargetSystem::Glpi, "/apirest.php/Ticket"),
    (TargetSystem::Freshservice, "/api/v2/tickets"),
    (TargetSystem::Webhook, "/hook"),
];

#[tokio::test]
async fn an_outage_delays_every_ticket_but_loses_and_duplicates_none() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    app.set_mock(Mock::Down);
    let mut requests = Vec::new();
    for (target, path) in TARGETS {
        let (id, token) = submit(&app, target, mapping(&[("summary", "x")])).await;
        assert_eq!(app.instance_status(id).await, "submitting");
        requests.push((id, token, path));
    }
    for _ in 0..3 {
        app.skip_retry_delay().await;
        app.deliver().await;
    }
    for (id, token, path) in &requests {
        let t = ticket(&app, *id).await;
        assert_eq!(t.dispatch_status, DispatchStatus::Pending);
        assert_eq!(t.attempts, 3);
        assert!(t.next_attempt_at.unwrap() > chrono::Utc::now());
        assert_eq!(created(&app, path), 0);
        let page = web(
            &app,
            Method::GET,
            &format!("/requests/{id}"),
            token,
            None,
            vec![],
        )
        .await;
        assert!(
            page.body.contains("will be sent\n    automatically"),
            "{}",
            page.body
        );
        // Not just "503": the page is full of random ids, which can contain it.
        let error = "HTTP 503";
        assert!(t.last_error.unwrap().contains(error));
        assert!(!page.body.contains(error), "requesters don't see errors");
    }
    // Not due yet: nothing is attempted.
    app.deliver().await;
    assert_eq!(ticket(&app, requests[0].0).await.attempts, 3);

    app.set_mock(Mock::Up);
    app.skip_retry_delay().await;
    app.deliver().await;
    app.deliver().await;
    for (id, _, path) in &requests {
        assert_eq!(
            ticket(&app, *id).await.dispatch_status,
            DispatchStatus::Sent
        );
        assert_eq!(app.instance_status(*id).await, once_sent(path));
        assert_eq!(created(&app, path), 1, "{path}");
    }
    assert!(
        !app.notified()
            .iter()
            .any(|n| n.starts_with("dispatch_failed"))
    );
    app.teardown().await;
}

/// The target creates the ticket but we never get a good answer.
#[tokio::test]
async fn a_ticket_that_got_through_is_found_not_created_again() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    app.set_mock(Mock::CreatesButErrors);
    let mut requests = Vec::new();
    for (target, path) in &TARGETS[..3] {
        let (id, _) = submit(&app, *target, mapping(&[("summary", "x")])).await;
        requests.push((id, path));
    }
    app.deliver().await;
    app.set_mock(Mock::Up);
    app.skip_retry_delay().await;
    app.deliver().await;
    for (id, path) in requests {
        let t = ticket(&app, id).await;
        assert_eq!(t.dispatch_status, DispatchStatus::Sent, "{path}");
        assert!(t.external_ticket_url.is_some());
        assert_eq!(created(&app, path), 1, "{path}");
        assert_eq!(app.instance_status(id).await, "submitted");
    }
    app.teardown().await;
}

/// A webhook can't be searched, so its retries carry the same key instead.
#[tokio::test]
async fn webhook_retries_repeat_their_idempotency_key() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    app.set_mock(Mock::CreatesButErrors);
    let (id, _) = submit(&app, TargetSystem::Webhook, mapping(&[("a", "b")])).await;
    app.deliver().await;
    app.set_mock(Mock::Up);
    app.skip_retry_delay().await;
    app.deliver().await;
    let keys: Vec<_> = app
        .dispatched()
        .into_iter()
        .filter(|(p, _)| p == "idempotency-key")
        .map(|(_, k)| k)
        .collect();
    let expected = json!(ticket(&app, id).await.reference());
    assert_eq!(keys, vec![expected.clone(), expected]);
    app.teardown().await;
}

/// A process that dies mid-send leaves its claim behind.
#[tokio::test]
async fn a_crash_mid_send_is_checked_and_retried_after_the_lease() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (id, _) = submit(&app, TargetSystem::Jira, mapping(&[("summary", "x")])).await;
    let t = ticket(&app, id).await;
    assert!(
        tickets::claim(app.pool(), t.id, 180)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        tickets::claim(app.pool(), t.id, 180)
            .await
            .unwrap()
            .is_none()
    );
    app.deliver().await;
    assert_eq!(created(&app, "/rest/api/3/issue"), 0, "still leased");
    assert!(ticket(&app, id).await.maybe_delivered);

    app.skip_retry_delay().await;
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "submitted");
    assert_eq!(created(&app, "/rest/api/3/issue"), 1);
    app.teardown().await;
}

#[tokio::test]
async fn requests_interrupted_between_steps_are_recovered() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    // Delivered, but the process died before the request moved on.
    let (delivered, _) = submit(&app, TargetSystem::Webhook, mapping(&[("a", "b")])).await;
    let t = ticket(&app, delivered).await;
    tickets::mark_sent(app.pool(), &t, "X-1", None, None)
        .await
        .unwrap();
    // Ready for a ticket, but the web request died before queueing it.
    let (unqueued, _) = submit(&app, TargetSystem::Webhook, mapping(&[("a", "b")])).await;
    sqlx::query("DELETE FROM tickets WHERE workflow_instance_id = ?")
        .bind(unqueued)
        .execute(app.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE workflow_instances SET status = 'in_progress', \
         updated_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 10 MINUTE) WHERE id = ?",
    )
    .bind(unqueued)
    .execute(app.pool())
    .await
    .unwrap();

    // An unanswered form is not "interrupted", however old.
    let form_item = app
        .item_with_workflow(
            ServiceKind::Request,
            vec![super::structured_forms::needs_group()],
            None,
        )
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let (_, open) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": form_item.id })),
        )
        .await;
    sqlx::query(
        "UPDATE workflow_instances SET updated_at = DATE_SUB(CURRENT_TIMESTAMP, INTERVAL 10 MINUTE) \
         WHERE id = ?",
    )
    .bind(open["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .execute(app.pool())
    .await
    .unwrap();

    let stalled = instances::list_ready_without_ticket(app.pool(), 300)
        .await
        .unwrap();
    assert_eq!(stalled.iter().map(|i| i.id).collect::<Vec<_>>(), [unqueued]);
    crate::dispatch::recover(&app.state, 300).await.unwrap();
    assert_eq!(app.instance_status(delivered).await, "completed");
    assert_eq!(app.instance_status(unqueued).await, "submitting");
    app.deliver().await;
    assert_eq!(app.instance_status(unqueued).await, "completed");
    assert_eq!(created(&app, "/hook"), 1);
    app.teardown().await;
}

#[tokio::test]
async fn a_request_can_only_be_queued_once() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (id, _) = submit(&app, TargetSystem::Webhook, mapping(&[("a", "b")])).await;
    let queued = tickets::queue(
        app.pool(),
        Uuid::new_v4(),
        id,
        "submit",
        &json!({}),
        Ok((TargetSystem::Webhook, None, &json!({}))),
    )
    .await
    .unwrap();
    assert!(!queued);
    let deps = crate::orchestrator::Deps::from_state(&app.state);
    let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
    crate::orchestrator::resume_ready(&deps, &instance)
        .await
        .unwrap();
    app.deliver().await;
    assert_eq!(created(&app, "/hook"), 1);
    app.teardown().await;
}

#[tokio::test]
async fn a_target_that_refuses_labels_still_gets_the_ticket() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    app.set_mock(Mock::RefusesTags);
    let (id, _) = submit(&app, TargetSystem::Jira, mapping(&[("summary", "x")])).await;
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "submitted");
    assert_eq!(created(&app, "/rest/api/3/issue"), 1);
    app.teardown().await;
}

async fn post(app: &TestApp, uri: &str, token: &str, fields: &[(&str, String)]) -> Page {
    web(
        app,
        Method::POST,
        uri,
        token,
        Some("application/x-www-form-urlencoded"),
        form(fields),
    )
    .await
}

#[tokio::test]
async fn a_refused_ticket_is_reported_once_and_can_be_resent() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, admin_token) = app.user(Role::Admin).await;
    app.set_mock(Mock::Refuses);
    let (id, token) = submit(&app, TargetSystem::Jira, mapping(&[("summary", "x")])).await;
    let (second, _) = submit(&app, TargetSystem::Jira, mapping(&[("summary", "y")])).await;
    app.deliver().await;
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "failed");
    assert_eq!(app.instance_status(second).await, "failed");
    let emails: Vec<_> = app
        .notified()
        .into_iter()
        .filter(|n| n.contains(&admin.email))
        .collect();
    assert_eq!(emails, [format!("dispatch_failed:{}:2", admin.email)]);

    let t = ticket(&app, id).await;
    let uri = format!("/admin/dispatch/{}/resend", t.id);
    for (who, expected) in [
        (&token, StatusCode::FORBIDDEN),
        (&admin_token, StatusCode::OK),
    ] {
        let page = web(&app, Method::GET, "/admin/dispatch", who, None, vec![]).await;
        assert_eq!(page.status, expected);
        if expected == StatusCode::OK {
            assert!(page.body.contains("HTTP 400"), "{}", page.body);
        }
    }
    assert_eq!(
        post(&app, &uri, &token, &[]).await.status,
        StatusCode::FORBIDDEN
    );

    app.set_mock(Mock::Up);
    assert_eq!(
        post(&app, &uri, &admin_token, &[]).await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post(&app, &uri, &admin_token, &[]).await.status,
        StatusCode::CONFLICT,
        "already re-sent"
    );
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "submitted");
    assert_eq!(app.instance_status(second).await, "failed");
    assert_eq!(created(&app, "/rest/api/3/issue"), 1);
    app.teardown().await;
}

#[tokio::test]
async fn a_broken_mapping_fails_quietly_for_the_requester_and_an_admin_fixes_it() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin_token) = app.user(Role::Admin).await;
    let (id, _) = submit(
        &app,
        TargetSystem::Webhook,
        mapping(&[("summary", "{{ answers.no_such_field }}")]),
    )
    .await;
    assert_eq!(app.instance_status(id).await, "failed");
    let t = ticket(&app, id).await;
    assert!(t.rendered_payload_json.is_none());
    assert!(
        t.last_error.as_deref().unwrap().contains("no_such_field"),
        "{:?}",
        t.last_error
    );

    let page_uri = format!("/admin/dispatch/{}", t.id);
    let page = web(&app, Method::GET, &page_uri, &admin_token, None, vec![]).await;
    assert!(page.body.contains("no_such_field"), "{}", page.body);

    let uri = format!("{page_uri}/resend");
    let fields = |mapping: &str| {
        [
            ("target_system", "webhook".to_string()),
            ("field_mapping_json", mapping.to_string()),
            ("save_to_workflow", "true".to_string()),
        ]
    };
    for bad in ["not json", r#"{"summary": "{{ nope }}"}"#] {
        let page = post(&app, &uri, &admin_token, &fields(bad)).await;
        assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(app.instance_status(id).await, "failed");
    }
    let page = post(&app, &uri, &admin_token, &fields(r#"{"summary": "Fixed"}"#)).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    app.deliver().await;
    assert_eq!(app.instance_status(id).await, "completed");
    let (_, sent) = app
        .dispatched()
        .into_iter()
        .find(|(p, _)| p == "/hook")
        .unwrap();
    assert_eq!(sent["summary"], "Fixed");

    let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
    let definition = workflow_definitions::get_by_id(app.pool(), instance.workflow_definition_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        definition.field_mapping.unwrap().0["summary"],
        "Fixed",
        "saved for future requests"
    );
    let (audited,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM audit_log WHERE action IN \
         ('ticket.resend', 'workflow_definition.ticket_mapping.update')",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(audited, 2);
    app.teardown().await;
}
