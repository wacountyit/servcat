use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_model::{FieldMapping, Role, ServiceKind, TargetSystem};

use super::{
    harness::TestApp,
    structured_forms::{PNG, needs_group, photo_step},
};

fn mapping(pairs: &[(&str, &str)]) -> FieldMapping {
    FieldMapping(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

/// Runs one gated request through to dispatch against `target`, returning
/// the body each connector actually sent.
async fn dispatch_one(app: &TestApp, target: TargetSystem, field_mapping: FieldMapping) -> String {
    let item = app
        .item_with_workflow(
            ServiceKind::Troubleshooting,
            vec![needs_group(), photo_step()],
            Some((target, field_mapping)),
        )
        .await;
    let checklist = app.checklist(&item).await;
    let (_, token) = app.user(Role::Requester).await;

    let (status, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({
                "catalog_item_id": item.id,
                "self_help": {
                    "checklist_version": checklist.checklist.version,
                    "checked_item_ids": checklist.required_item_ids().collect::<Vec<_>>(),
                },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{instance}");
    let id = instance["id"].as_str().unwrap().to_string();

    let (status, _) = app
        .request(
            Method::POST,
            &format!("/api/instances/{id}/answers"),
            &token,
            Some(json!({ "values": {
                "start_date": "2026-11-02",
                "desk_phone": true,
                "provides_mobile": true,
                "mobile_number": "555-0100",
                "areas": ["lobby", "annex"],
            }})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, upload) = app
        .raw(
            &format!("/api/instances/{id}/uploads/id_photo"),
            &token,
            "me.png",
            PNG.to_vec(),
        )
        .await;
    let (status, done) = app
        .request(
            Method::POST,
            &format!("/api/instances/{id}/answers"),
            &token,
            Some(json!({ "values": { "id_photo": { "upload_id": upload["upload_id"] } } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(
        app.submitted(&done).await,
        if target == TargetSystem::Webhook {
            "completed"
        } else {
            "submitted"
        }
    );

    let ticket_path = match target {
        TargetSystem::Jira => "/rest/api/3/issue",
        TargetSystem::Glpi => "/apirest.php/Ticket",
        TargetSystem::Freshservice => "/api/v2/tickets",
        TargetSystem::Webhook => "/hook",
    };
    let (_, body) = app
        .dispatched()
        .into_iter()
        .rev()
        .find(|(path, _)| path == ticket_path)
        .expect("ticket was dispatched");
    serde_json::to_string(&body).unwrap()
}

fn assert_has_structured_answers_and_attestation(target: TargetSystem, sent: &str) {
    for expected in [
        "Request details",
        "Needs desk phone: Yes",
        "Will provide own mobile number: Yes",
        "Mobile number: 555-0100",
        "Door access areas: Main lobby, Annex",
        "Start date: 2026-11-02",
        "ID photo: me.png (image/png, 1 KB)",
        "https://servcat.example/requests/",
        "Fulfillment tasks",
        "Telephone & Mobile: Needs desk phone",
        "Self-help steps confirmed by requester (checklist version",
        "[x] Restarted",
        "[x] Updated",
        "[ ] Optional extra",
    ] {
        let expected_escaped = match target {
            // HTML bodies escape '&'.
            TargetSystem::Glpi | TargetSystem::Freshservice => expected.replace('&', "&amp;"),
            _ => expected.to_string(),
        };
        assert!(
            sent.contains(&expected_escaped),
            "{target:?} payload is missing {expected:?}: {sent}"
        );
    }
}

#[tokio::test]
async fn every_connector_payload_carries_labelled_answers_and_the_attestation() {
    let Some(app) = TestApp::setup().await else {
        return;
    };

    let jira = dispatch_one(
        &app,
        TargetSystem::Jira,
        mapping(&[
            ("project.key", "IT"),
            ("issuetype.name", "Task"),
            ("summary", "{{ instance.catalog_item_name }}"),
            ("description", "Requested by {{ requester.display_name }}"),
        ]),
    )
    .await;
    assert_has_structured_answers_and_attestation(TargetSystem::Jira, &jira);
    assert!(
        jira.contains(r#""type":"doc""#),
        "Jira body must be ADF: {jira}"
    );
    assert!(jira.contains("Requested by Test User"));

    let glpi = dispatch_one(
        &app,
        TargetSystem::Glpi,
        mapping(&[("name", "{{ instance.catalog_item_name }}")]),
    )
    .await;
    assert_has_structured_answers_and_attestation(TargetSystem::Glpi, &glpi);
    assert!(glpi.contains("<li>Needs desk phone: Yes</li>"));

    let freshservice = dispatch_one(
        &app,
        TargetSystem::Freshservice,
        mapping(&[
            ("subject", "{{ instance.catalog_item_name }}"),
            ("email", "{{ requester.email }}"),
        ]),
    )
    .await;
    assert_has_structured_answers_and_attestation(TargetSystem::Freshservice, &freshservice);

    let webhook = dispatch_one(
        &app,
        TargetSystem::Webhook,
        mapping(&[("summary", "{{ instance.catalog_item_name }}")]),
    )
    .await;
    assert_has_structured_answers_and_attestation(TargetSystem::Webhook, &webhook);
    assert!(webhook.contains(r#""servcat":{"#), "{webhook}");

    app.teardown().await;
}

#[tokio::test]
async fn a_mapping_that_places_ticket_body_itself_is_not_appended_to_twice() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let sent = dispatch_one(
        &app,
        TargetSystem::Webhook,
        mapping(&[("description", "Custom intro\n{{ ticket_body }}")]),
    )
    .await;
    assert_eq!(sent.matches("Needs desk phone: Yes").count(), 1, "{sent}");
    assert!(sent.contains("Custom intro"));
    app.teardown().await;
}
