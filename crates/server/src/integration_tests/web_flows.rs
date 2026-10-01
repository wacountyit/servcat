//! The server-rendered UI with no JavaScript: plain form posts, exactly
//! what a browser with scripting disabled (or the Tauri shell before its
//! scripts load) would send.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use servcat_db::repositories::instances;
use servcat_model::{InputType, Role, ServiceKind, Step, StepKind};

use super::{
    harness::TestApp,
    structured_forms::{PNG, needs_group, photo_step},
};

pub struct Page {
    pub status: StatusCode,
    pub location: Option<String>,
    pub body: String,
}

pub async fn web(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Page {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, format!("sc_at={token}"));
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    let response = app.send_raw(builder.body(Body::from(body)).unwrap()).await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(response.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap();
    Page {
        status,
        location,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

pub fn form(pairs: &[(&str, String)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())))
        .finish()
        .into_bytes()
}

pub const BOUNDARY: &str = "servcat-test-boundary";

/// `parts` are `(name, value)` text fields; `file` is `(name, filename, bytes)`.
pub fn multipart(parts: &[(&str, &str)], file: Option<(&str, &str, &[u8])>) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in parts {
        out.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((name, filename, bytes)) = file {
        out.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"; \
                 filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    out
}

pub fn multipart_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

/// The `<button ... id="self-help-request" ...>` tag.
fn request_button(body: &str) -> &str {
    let start = body
        .find("id=\"self-help-request\"")
        .expect("request button rendered");
    let tag_start = body[..start].rfind("<button").unwrap();
    let tag_end = start + body[start..].find('>').unwrap();
    &body[tag_start..=tag_end]
}

#[tokio::test]
async fn no_js_checklist_flow_enables_request_only_once_every_step_is_saved() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(
            ServiceKind::Troubleshooting,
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
            }],
            None,
        )
        .await;
    let checklist = app.checklist(&item).await;
    let (_, token) = app.user(Role::Requester).await;
    let ids: Vec<String> = checklist.items.iter().map(|i| i.id.to_string()).collect();
    let version = checklist.checklist.version.to_string();
    let item_uri = format!("/catalog/{}", item.id);

    let page = web(&app, Method::GET, &item_uri, &token, None, vec![]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Before you submit a request"));
    assert!(
        page.body
            .contains("Most of these issues are resolved by the steps below.")
    );
    assert!(page.body.contains("<summary>How?</summary>"));
    assert!(page.body.contains("<strong>Windows:</strong> do the thing"));
    assert!(page.body.contains("aria-live=\"polite\">0 of 2 done"));
    assert!(page.body.contains("None of these apply to me"));
    assert!(request_button(&page.body).contains("disabled"));

    // Requesting with a step unchecked re-renders with the error and keeps
    // what was checked.
    let page = web(
        &app,
        Method::POST,
        &format!("{item_uri}/request"),
        &token,
        Some("application/x-www-form-urlencoded"),
        form(&[
            ("checklist_version", version.clone()),
            ("item", ids[0].clone()),
        ]),
    )
    .await;
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        page.body.contains("still unchecked: Updated"),
        "{}",
        page.body
    );
    assert!(page.body.contains("1 of 2 done"));

    // "Save my progress" with both required steps, then a fresh load (a
    // refresh) shows them still checked and Request enabled.
    let page = web(
        &app,
        Method::POST,
        &format!("{item_uri}/checklist"),
        &token,
        Some("application/x-www-form-urlencoded"),
        form(&[
            ("checklist_version", version.clone()),
            ("item", ids[0].clone()),
            ("item", ids[1].clone()),
        ]),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    let page = web(&app, Method::GET, &item_uri, &token, None, vec![]).await;
    assert!(page.body.contains("2 of 2 done"));
    assert!(!request_button(&page.body).contains("disabled"));

    let page = web(
        &app,
        Method::POST,
        &format!("{item_uri}/request"),
        &token,
        Some("application/x-www-form-urlencoded"),
        form(&[
            ("checklist_version", version),
            ("item", ids[0].clone()),
            ("item", ids[1].clone()),
        ]),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert!(page.location.unwrap().starts_with("/requests/"));

    app.teardown().await;
}

#[tokio::test]
async fn no_js_bypass_button_starts_the_request() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Troubleshooting, vec![], None)
        .await;
    let checklist = app.checklist(&item).await;
    let (_, token) = app.user(Role::Requester).await;
    let page = web(
        &app,
        Method::POST,
        &format!("/catalog/{}/request", item.id),
        &token,
        Some("application/x-www-form-urlencoded"),
        form(&[
            ("checklist_version", checklist.checklist.version.to_string()),
            ("bypass", "lost_device".into()),
        ]),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    app.teardown().await;
}

#[tokio::test]
async fn no_js_intake_form_round_trips_errors_files_and_labels() {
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
    let page = web(
        &app,
        Method::POST,
        &format!("/catalog/{}/request", item.id),
        &token,
        Some("application/x-www-form-urlencoded"),
        vec![],
    )
    .await;
    let request_uri = page.location.unwrap();
    let id: uuid::Uuid = request_uri
        .trim_start_matches("/requests/")
        .parse()
        .unwrap();

    let page = web(&app, Method::GET, &request_uri, &token, None, vec![]).await;
    assert!(page.body.contains("What does this person need?"));
    assert!(page.body.contains("type=\"date\""));
    assert!(
        page.body
            .contains("<legend class=\"field-label\">Needs desk phone")
    );
    assert!(page.body.contains("data-show-if-field=\"provides_mobile\""));
    assert!(
        page.body
            .contains("Only needed if &quot;Will provide own mobile number&quot; is Yes.")
    );
    assert!(page.body.contains("value=\"lobby\""));

    // Missing desk phone answer: 422 with an error summary and values kept.
    let answer_uri = format!("{request_uri}/answer");
    let page = web(
        &app,
        Method::POST,
        &answer_uri,
        &token,
        Some(&multipart_type()),
        multipart(
            &[
                ("step_id", "needs"),
                ("start_date", "2026-11-02"),
                ("provides_mobile", "false"),
                ("areas", "annex"),
            ],
            None,
        ),
    )
    .await;
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(page.body.contains("Please fix the following"));
    assert!(
        page.body
            .contains("<a href=\"#f-desk-phone\">Needs desk phone</a>: Choose Yes or No.")
    );
    assert!(page.body.contains("value=\"2026-11-02\""));

    let page = web(
        &app,
        Method::POST,
        &answer_uri,
        &token,
        Some(&multipart_type()),
        multipart(
            &[
                ("step_id", "needs"),
                ("start_date", "2026-11-02"),
                ("desk_phone", "true"),
                ("provides_mobile", "false"),
                ("areas", "annex"),
                ("areas", "lobby"),
            ],
            None,
        ),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);

    let page = web(&app, Method::GET, &request_uri, &token, None, vec![]).await;
    assert!(page.body.contains("enctype=\"multipart/form-data\""));
    assert!(page.body.contains("type=\"file\""));
    assert!(page.body.contains("accept=\"image/png,image/jpeg\""));

    let page = web(
        &app,
        Method::POST,
        &answer_uri,
        &token,
        Some(&multipart_type()),
        multipart(&[("step_id", "photo")], Some(("id_photo", "me.png", PNG))),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);

    let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
    assert_eq!(
        instance.answers_json["areas"],
        serde_json::json!(["annex", "lobby"])
    );
    let page = web(&app, Method::GET, &request_uri, &token, None, vec![]).await;
    assert!(
        page.body
            .contains("<th scope=\"row\">Needs desk phone</th><td>Yes</td>")
    );
    assert!(
        page.body
            .contains("<th scope=\"row\">Door access areas</th><td>Annex, Main lobby</td>")
    );
    let upload_id = instance.answers_json["id_photo"]["upload_id"]
        .as_str()
        .unwrap();
    assert!(
        page.body
            .contains(&format!("/requests/{id}/files/{upload_id}"))
    );

    // A replayed post for a step already answered is ignored, not re-applied.
    let page = web(
        &app,
        Method::POST,
        &answer_uri,
        &token,
        Some(&multipart_type()),
        multipart(&[("step_id", "needs"), ("desk_phone", "false")], None),
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    let instance = instances::get_by_id(app.pool(), id).await.unwrap().unwrap();
    assert_eq!(instance.answers_json["desk_phone"], true);

    app.teardown().await;
}

#[tokio::test]
async fn admin_checklist_editor_bumps_the_version_on_every_item_change() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    let (_, admin) = app.user(Role::Admin).await;
    let (_, requester) = app.user(Role::Requester).await;
    let base = format!("/admin/catalog/{}/checklist", item.id);
    let post = |uri: String, pairs: Vec<(&'static str, String)>| {
        let app = &app;
        let admin = admin.clone();
        async move {
            web(
                app,
                Method::POST,
                &uri,
                &admin,
                Some("application/x-www-form-urlencoded"),
                form(&pairs),
            )
            .await
        }
    };

    assert_eq!(
        web(&app, Method::GET, &base, &requester, None, vec![])
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let page = web(&app, Method::GET, &base, &admin, None, vec![]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Checklist version 1."));

    post(
        format!("{base}/kind"),
        vec![("kind", "troubleshooting".into())],
    )
    .await;
    post(
        format!("{base}/items"),
        vec![("label", "First".into()), ("required", "true".into())],
    )
    .await;
    post(
        format!("{base}/items"),
        vec![("label", "Second".into()), ("help_text", "- a\n- b".into())],
    )
    .await;
    let checklist = servcat_db::repositories::checklists::get_for_service(app.pool(), item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checklist.checklist.version, 3);
    assert!(!checklist.items[1].required);
    post(
        format!("{base}/items/{}/move", checklist.items[1].id),
        vec![("direction", "up".into())],
    )
    .await;
    let bad = post(
        format!("{base}/bypasses"),
        vec![
            ("label", "Lost".into()),
            ("reason_code", "Not A Slug".into()),
        ],
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    post(
        format!("{base}/bypasses"),
        vec![("label", "Lost".into()), ("reason_code", "lost".into())],
    )
    .await;

    let checklist = servcat_db::repositories::checklists::get_for_service(app.pool(), item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checklist.checklist.version, 4);
    assert_eq!(
        checklist
            .items
            .iter()
            .map(|i| i.label.as_str())
            .collect::<Vec<_>>(),
        ["Second", "First"]
    );
    assert_eq!(checklist.bypasses.len(), 1);

    let page = web(&app, Method::GET, &base, &admin, None, vec![]).await;
    assert!(
        page.body
            .contains("This checklist is currently gating requests.")
    );
    assert!(page.body.contains("<li>a</li><li>b</li>"));

    app.teardown().await;
}
