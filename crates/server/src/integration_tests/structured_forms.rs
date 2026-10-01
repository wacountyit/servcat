use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value as JsonValue, json};
use servcat_model::{
    FileConstraints, FormField, InputType, QuestionOption, Role, ServiceKind, ShowIf, Step,
    StepKind,
};

use super::harness::TestApp;

pub fn field(key: &str, label: &str, input_type: InputType) -> FormField {
    FormField {
        field_key: key.into(),
        label: label.into(),
        input_type,
        required: true,
        options: vec![],
        help_text: None,
        show_if: None,
        file: None,
        queue: None,
        child_service: None,
    }
}

pub fn needs_group() -> Step {
    let opt = |value: &str, label: &str| QuestionOption {
        value: value.into(),
        label: label.into(),
        help_text: None,
        queue: None,
    };
    Step {
        id: "needs".into(),
        label: "What does this person need?".into(),
        kind: StepKind::Group {
            fields: vec![
                field("start_date", "Start date", InputType::Date),
                FormField {
                    queue: Some("Telephone & Mobile".into()),
                    child_service: None,
                    ..field("desk_phone", "Needs desk phone", InputType::YesNo)
                },
                field(
                    "provides_mobile",
                    "Will provide own mobile number",
                    InputType::YesNo,
                ),
                FormField {
                    show_if: Some(ShowIf {
                        field: "provides_mobile".into(),
                        equals: json!(true),
                    }),
                    ..field("mobile_number", "Mobile number", InputType::Text)
                },
                FormField {
                    options: vec![opt("lobby", "Main lobby"), opt("annex", "Annex")],
                    ..field("areas", "Door access areas", InputType::CheckboxGroup)
                },
            ],
            next: "photo".into(),
        },
    }
}

pub fn photo_step() -> Step {
    Step {
        id: "photo".into(),
        label: "ID photo".into(),
        kind: StepKind::Group {
            fields: vec![FormField {
                file: Some(FileConstraints {
                    accept: vec!["image/png".into(), "image/jpeg".into()],
                    max_bytes: 1024 * 1024,
                }),
                ..field("id_photo", "ID photo", InputType::File)
            }],
            next: "submit".into(),
        },
    }
}

pub const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];

#[tokio::test]
async fn group_answers_are_validated_together_and_respect_show_if() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(
            ServiceKind::Request,
            vec![needs_group(), photo_step()],
            None,
        )
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let (_, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    let id = instance["id"].as_str().unwrap().to_string();
    let answers_uri = format!("/api/instances/{id}/answers");

    // Saying "yes, I'll provide a mobile number" makes the number required;
    // a bad date and an unknown option are reported per field.
    let (status, body) = app
        .request(
            Method::POST,
            &answers_uri,
            &token,
            Some(json!({ "values": {
                "start_date": "next monday",
                "desk_phone": true,
                "provides_mobile": "yes",
                "areas": ["lobby", "roof"],
            }})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let errors = body["field_errors"].as_object().unwrap();
    let mut keys: Vec<&str> = errors.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["areas", "mobile_number", "start_date"], "{body}");

    // Valid now; the hidden mobile number is dropped, not stored.
    let (status, body) = app
        .request(
            Method::POST,
            &answers_uri,
            &token,
            Some(json!({ "values": {
                "start_date": "2026-11-02",
                "desk_phone": true,
                "provides_mobile": false,
                "mobile_number": "555-0100",
                "areas": ["lobby"],
            }})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["current_step_id"], "photo");
    assert_eq!(body["answers_json"]["provides_mobile"], false);
    assert!(body["answers_json"].get("mobile_number").is_none());

    app.teardown().await;
}

#[tokio::test]
async fn file_fields_only_accept_this_requests_own_sniffed_uploads() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![photo_step()], None)
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let (_, other_token) = app.user(Role::Requester).await;
    let start = |token: String| {
        let app = &app;
        async move {
            let (_, instance) = app
                .request(
                    Method::POST,
                    "/api/instances",
                    &token,
                    Some(json!({ "catalog_item_id": item.id })),
                )
                .await;
            instance["id"].as_str().unwrap().to_string()
        }
    };
    let id = start(token.clone()).await;
    let other_id = start(other_token.clone()).await;

    // Not an image, whatever its name says.
    let (status, _) = app
        .raw(
            &format!("/api/instances/{id}/uploads/id_photo"),
            &token,
            "photo.png",
            b"<svg onload=alert(1)>".to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Someone else can't attach a file to this request.
    let (status, _) = app
        .raw(
            &format!("/api/instances/{id}/uploads/id_photo"),
            &other_token,
            "photo.png",
            PNG.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, upload) = app
        .raw(
            &format!("/api/instances/{id}/uploads/id_photo"),
            &token,
            "C:\\fakepath\\me.png",
            PNG.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{upload}");
    assert_eq!(upload["filename"], "me.png");
    assert_eq!(upload["content_type"], "image/png");
    let upload_id = upload["upload_id"].as_str().unwrap().to_string();

    // Another request can't claim this upload, nor a forged descriptor.
    for (instance, tok, value) in [
        (&other_id, &other_token, json!({ "upload_id": upload_id })),
        (
            &id,
            &token,
            json!({ "upload_id": uuid::Uuid::new_v4(), "filename": "x.png", "content_type": "image/png", "size_bytes": 1 }),
        ),
    ] {
        let (status, _) = app
            .request(
                Method::POST,
                &format!("/api/instances/{instance}/answers"),
                tok,
                Some(json!({ "values": { "id_photo": value } })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    let (status, body) = app
        .request(
            Method::POST,
            &format!("/api/instances/{id}/answers"),
            &token,
            Some(json!({ "values": { "id_photo": { "upload_id": upload_id } } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["answers_json"]["id_photo"]["size_bytes"], PNG.len());

    // The owner can fetch it back; another requester and the public
    // /uploads route can't.
    let fetch = |tok: &str| {
        Request::builder()
            .uri(format!("/api/instances/{id}/files/{upload_id}"))
            .header("authorization", format!("Bearer {tok}"))
            .body(Body::empty())
            .unwrap()
    };
    let response = app.send_raw(fetch(&token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        app.send_raw(fetch(&other_token)).await.status(),
        StatusCode::FORBIDDEN
    );
    let public = Request::builder()
        .uri(format!("/uploads/intake/{id}/{upload_id}.png"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.send_raw(public).await.status(), StatusCode::NOT_FOUND);

    app.teardown().await;
}

#[tokio::test]
async fn single_questions_are_now_validated_too() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(
            ServiceKind::Request,
            vec![Step {
                id: "q1".into(),
                label: "Room".into(),
                kind: StepKind::Question {
                    field_key: "room".into(),
                    input_type: InputType::Text,
                    required: true,
                    options: vec![],
                    next: "submit".into(),
                },
            }],
            None,
        )
        .await;
    let (_, token) = app.user(Role::Requester).await;
    let (_, instance) = app
        .request(
            Method::POST,
            "/api/instances",
            &token,
            Some(json!({ "catalog_item_id": item.id })),
        )
        .await;
    let uri = format!(
        "/api/instances/{}/answers",
        instance["id"].as_str().unwrap()
    );
    let (status, _) = app
        .request(
            Method::POST,
            &uri,
            &token,
            Some(json!({ "field_key": "room", "value": "   " })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = app
        .request(
            Method::POST,
            &uri,
            &token,
            Some(json!({ "field_key": "room", "value": 204 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["answers_json"]["room"],
        JsonValue::String("204".into())
    );
    app.teardown().await;
}
