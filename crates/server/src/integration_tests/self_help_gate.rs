use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_db::repositories::{checklists, instances};
use servcat_model::{
    ChecklistEventKind, InputType, Role, SelfHelpRecord, ServiceKind, Step, StepKind,
};

use super::harness::TestApp;

fn one_question() -> Vec<Step> {
    vec![Step {
        id: "q1".into(),
        label: "What happened?".into(),
        kind: StepKind::Question {
            field_key: "details".into(),
            input_type: InputType::TextArea,
            required: true,
            options: vec![],
            next: "submit".into(),
        },
    }]
}

#[tokio::test]
async fn troubleshooting_request_needs_a_current_complete_attestation() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Troubleshooting, one_question(), None)
        .await;
    let checklist = app.checklist(&item).await;
    let (requester, token) = app.user(Role::Requester).await;
    let version = checklist.checklist.version;
    let required: Vec<_> = checklist.required_item_ids().collect();

    // No attestation at all.
    let (status, body) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // A required item left unchecked.
    let (status, body) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": { "checklist_version": version, "checked_item_ids": [required[0]] },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"].as_str().unwrap().contains("Updated"),
        "{body}"
    );

    // Every item, but against a stale version.
    let (status, _) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": { "checklist_version": version - 1, "checked_item_ids": required },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Every required item against the current version.
    let (status, body) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": { "checklist_version": version, "checked_item_ids": required },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let instance_id = body["id"].as_str().unwrap().parse().unwrap();
    let instance = instances::get_by_id(app.pool(), instance_id)
        .await
        .unwrap()
        .unwrap();
    let record: SelfHelpRecord = serde_json::from_value(instance.self_help_json.unwrap()).unwrap();
    assert_eq!(record.checklist_version, version);
    assert_eq!(
        record.items.iter().map(|i| i.checked).collect::<Vec<_>>(),
        vec![true, true, false]
    );
    assert!(
        checklists::has_event(
            app.pool(),
            item.id,
            requester.id,
            version,
            ChecklistEventKind::Submitted
        )
        .await
        .unwrap()
    );

    app.teardown().await;
}

#[tokio::test]
async fn editing_the_checklist_makes_an_old_attestation_stale() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Troubleshooting, one_question(), None)
        .await;
    let before = app.checklist(&item).await;
    let (_, admin_token) = app.user(Role::Admin).await;
    let (_, token) = app.user(Role::Requester).await;

    let (status, after) = app
        .request(
            Method::PUT,
            &format!("/api/catalog/{}/checklist", item.id),
            &admin_token,
            Some(json!({ "items": [{ "label": "Restarted" }, { "label": "Brand new step" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(
        after["version"].as_i64().unwrap(),
        before.checklist.version as i64 + 1
    );

    let (status, _) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": {
                    "checklist_version": before.checklist.version,
                    "checked_item_ids": before.required_item_ids().collect::<Vec<_>>(),
                },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    app.teardown().await;
}

#[tokio::test]
async fn a_bypass_reason_gets_past_the_gate_and_an_unknown_one_does_not() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Troubleshooting, one_question(), None)
        .await;
    let checklist = app.checklist(&item).await;
    let (requester, token) = app.user(Role::Requester).await;

    let (status, _) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": { "bypass_reason_code": "not_a_reason" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, body) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": { "bypass_reason_code": "lost_device" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["self_help_json"]["bypass"]["reason_code"],
        "lost_device"
    );
    assert!(
        checklists::has_event(
            app.pool(),
            item.id,
            requester.id,
            checklist.checklist.version,
            ChecklistEventKind::Bypassed
        )
        .await
        .unwrap()
    );

    app.teardown().await;
}

#[tokio::test]
async fn urgent_and_request_items_are_never_gated_even_with_a_checklist() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, token) = app.user(Role::Requester).await;
    for kind in [ServiceKind::Urgent, ServiceKind::Request] {
        let item = app.item_with_workflow(kind, one_question(), None).await;
        app.checklist(&item).await;
        let (status, body) = app
            .request(
                Method::POST,
                "/api/instances",
                &token,
                Some(json!({ "catalog_item_id": item.id })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind:?}: {body}");
        assert!(body["self_help_json"].is_null());
    }
    app.teardown().await;
}

#[tokio::test]
async fn progress_and_views_feed_the_deflection_report() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Troubleshooting, one_question(), None)
        .await;
    let checklist = app.checklist(&item).await;
    let (_, admin_token) = app.user(Role::Admin).await;
    let (_, deflected_token) = app.user(Role::Requester).await;
    let (_, submitter_token) = app.user(Role::Requester).await;
    let required: Vec<_> = checklist.required_item_ids().collect();

    for token in [&deflected_token, &submitter_token] {
        let (status, view) = app
            .request(
                Method::GET,
                &format!("/api/catalog/{}/checklist", item.id),
                token,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["gated"], true);
    }

    // Saved progress round-trips, and completing it is a `completed` event.
    let (status, progress) = app
        .request(
            Method::POST,
            &format!("/api/catalog/{}/checklist/progress", item.id),
            &deflected_token,
            Some(json!({ "checklist_version": checklist.checklist.version, "checked_item_ids": required })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(progress["complete"], true);
    let (_, view) = app
        .request(
            Method::GET,
            &format!("/api/catalog/{}/checklist", item.id),
            &deflected_token,
            None,
        )
        .await;
    assert_eq!(view["checked_item_ids"].as_array().unwrap().len(), 2);

    let (status, _) = app
        .request(
            Method::POST,
            "/api/instances",
            &submitter_token,
            Some(json!({ "catalog_item_id": item.id, "self_help": { "bypass_reason_code": "lost_device" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, report) = app
        .request(
            Method::GET,
            &format!("/api/catalog/{}/checklist/report", item.id),
            &admin_token,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["viewers"], 2);
    assert_eq!(report["completions"], 1);
    assert_eq!(report["submissions"], 1);
    assert_eq!(report["bypasses"], 1);
    assert_eq!(report["deflection_rate"], 0.5);

    let (status, _) = app
        .request(
            Method::GET,
            &format!("/api/catalog/{}/checklist/report", item.id),
            &deflected_token,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    app.teardown().await;
}
