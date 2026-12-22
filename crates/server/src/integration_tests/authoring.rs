//! Workflow versions, and trying out a workflow's ticket.

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::{catalog, tickets, workflow_definitions};
use servcat_model::{Role, ServiceCatalogItem, WorkflowDefinition};
use servcat_workflow_engine::check::check_graph;
use uuid::Uuid;

use super::{
    harness::{Mock, TestApp},
    lifecycle::{get, post, ticket},
};

pub async fn call(
    app: &TestApp,
    method: Method,
    path: &str,
    token: &str,
    body: JsonValue,
) -> (StatusCode, JsonValue) {
    let body = Some(body).filter(|b| !b.is_null());
    app.request(method, &format!("/api{path}"), token, body)
        .await
}

pub async fn ok(
    app: &TestApp,
    method: Method,
    path: &str,
    token: &str,
    body: JsonValue,
) -> JsonValue {
    let (status, answer) = call(app, method.clone(), path, token, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {answer}");
    answer
}

/// Asks one question, then sends a ticket whose summary is `summary`.
pub fn workflow(name: &str, question: &str, summary: &str) -> JsonValue {
    json!({
        "name": name,
        "target_system": "webhook",
        "field_mapping": { "summary": summary },
        "graph": { "entry_step_id": "ask", "steps": [
            { "id": "ask", "label": question, "kind": { "type": "question", "field_key": "need",
                "input_type": "text", "required": true, "options": [], "next": "send" } },
            { "id": "send", "label": "Send", "kind": { "type": "submit_ticket", "next": "end" } },
            { "id": "end", "label": "Done", "kind": { "type": "end", "outcome": "completed" } },
        ] },
    })
}

fn id(value: &JsonValue) -> String {
    value["id"].as_str().unwrap().to_string()
}

async fn service(app: &TestApp, token: &str, workflow_id: &str) -> ServiceCatalogItem {
    let item = ok(
        app,
        Method::POST,
        "/catalog",
        token,
        json!({ "name": "Service", "workflow_definition_id": workflow_id }),
    )
    .await;
    let item: ServiceCatalogItem = serde_json::from_value(item).unwrap();
    item
}

async fn used_by(app: &TestApp, item: &ServiceCatalogItem) -> WorkflowDefinition {
    let item = catalog::get_by_id(app.pool(), item.id).await.unwrap();
    workflow_definitions::get_by_id(app.pool(), item.unwrap().workflow_definition_id)
        .await
        .unwrap()
        .unwrap()
}

async fn start(app: &TestApp, item: &ServiceCatalogItem, token: &str) -> Uuid {
    let body = json!({ "catalog_item_id": item.id });
    let started = ok(app, Method::POST, "/instances", token, body).await;
    id(&started).parse().unwrap()
}

async fn answer(app: &TestApp, instance: Uuid, token: &str) {
    let body = json!({ "field_key": "need", "value": "a chair" });
    let path = format!("/instances/{instance}/answers");
    ok(app, Method::POST, &path, token, body).await;
}

#[tokio::test]
async fn publishing_moves_services_but_not_requests_already_started() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, requester) = app.user(Role::Requester).await;
    let new = workflow("Chairs", "What?", "one");
    let v1 = id(&ok(
        &app,
        Method::POST,
        "/workflow-definitions",
        &admin,
        new.clone(),
    )
    .await);
    let path = |id: &str, action: &str| format!("/workflow-definitions/{id}{action}");

    // A draft can't be offered, and a name belongs to one workflow.
    let item = json!({ "name": "S", "workflow_definition_id": v1 });
    let (status, _) = call(&app, Method::POST, "/catalog", &admin, item).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, Method::POST, "/workflow-definitions", &admin, new).await;
    assert_eq!(status, StatusCode::CONFLICT);

    ok(
        &app,
        Method::POST,
        &path(&v1, "/publish"),
        &admin,
        json!(null),
    )
    .await;
    let item = service(&app, &admin, &v1).await;
    let early = start(&app, &item, &requester).await;

    // Editing makes one draft, whoever asks, and changes nothing yet.
    let edit = path(&v1, "/draft");
    let (a, b) = tokio::join!(
        ok(&app, Method::POST, &edit, &admin, json!(null)),
        ok(&app, Method::POST, &edit, &admin, json!(null)),
    );
    assert_eq!((id(&a), &a["version"]), (id(&b), &json!(2)));
    let v2 = id(&a);
    let mut change = workflow("ignored", "What exactly?", "two");
    change["revision"] = a["revision"].clone();
    let draft = path(&v2, "");
    let saves = tokio::join!(
        call(&app, Method::PUT, &draft, &admin, change.clone()),
        call(&app, Method::PUT, &draft, &admin, change.clone()),
    );
    let mut codes = [saves.0.0, saves.1.0];
    codes.sort();
    assert_eq!(codes, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(used_by(&app, &item).await.version, 1);
    let diff = ok(
        &app,
        Method::GET,
        &path(&v2, &format!("/diff?from={v1}")),
        &admin,
        json!(null),
    )
    .await;
    assert_eq!(diff["steps"][0]["step"], "What exactly? (ask)");
    assert_eq!(diff["ticket"][0]["to"], "two");
    // A published version is never edited.
    change["revision"] = json!(0);
    let (status, _) = call(&app, Method::PUT, &path(&v1, ""), &admin, change).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let published = ok(
        &app,
        Method::POST,
        &path(&v2, "/publish"),
        &admin,
        json!(null),
    )
    .await;
    assert_eq!(published["name"], "Chairs");
    assert_eq!(used_by(&app, &item).await.version, 2);
    let late = start(&app, &item, &requester).await;
    answer(&app, early, &requester).await;
    answer(&app, late, &requester).await;
    let summary = async |i| ticket(&app, i).await.rendered_payload_json.unwrap()["summary"].clone();
    assert_eq!(
        (summary(early).await, summary(late).await),
        (json!("one"), json!("two"))
    );

    // Going back, then on again from there.
    ok(
        &app,
        Method::POST,
        &path(&v1, "/publish"),
        &admin,
        json!(null),
    )
    .await;
    assert_eq!(used_by(&app, &item).await.version, 1);
    let v3 = ok(
        &app,
        Method::POST,
        &path(&v1, "/draft"),
        &admin,
        json!(null),
    )
    .await;
    assert_eq!(v3["version"], 3);
    assert_eq!(v3["field_mapping"]["summary"], "one");
    let (status, _) = call(&app, Method::DELETE, &path(&v1, ""), &admin, json!(null)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    ok(
        &app,
        Method::DELETE,
        &path(&id(&v3), ""),
        &admin,
        json!(null),
    )
    .await;

    // In use, so it can't be archived until the service is taken down.
    let archive = path(&v1, "/unpublish");
    let (status, why) = call(&app, Method::POST, &archive, &admin, json!(null)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(why["error"].as_str().unwrap().contains("Service"), "{why}");
    sqlx::query("UPDATE service_catalog_items SET is_active = FALSE")
        .execute(app.pool())
        .await
        .unwrap();
    ok(&app, Method::POST, &archive, &admin, json!(null)).await;
    let offered = ok(
        &app,
        Method::GET,
        "/workflow-definitions?published_only=true",
        &admin,
        json!(null),
    )
    .await;
    assert_eq!(offered, json!([]));

    let copy = ok(
        &app,
        Method::POST,
        &path(&v2, "/copy"),
        &admin,
        json!({ "name": "Desks" }),
    )
    .await;
    assert_eq!(
        (&copy["version"], &copy["published_at"]),
        (&json!(1), &json!(null))
    );
    assert_eq!(copy["field_mapping"]["summary"], "two");
    app.teardown().await;
}

#[tokio::test]
async fn what_would_not_work_cannot_be_published() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let mut nowhere = workflow("Nowhere", "What?", "x");
    nowhere["graph"]["steps"][0]["kind"]["next"] = json!("missing");
    let mut typo = workflow("Typo", "What?", "{{ answers.ned }}");
    for (new, reason) in [
        (nowhere, "missing"),
        (typo.clone(), "answers.ned"),
        (workflow("Syntax", "What?", "{{ answers.need"), "summary"),
    ] {
        let made = ok(&app, Method::POST, "/workflow-definitions", &admin, new).await;
        let path = format!("/workflow-definitions/{}/publish", id(&made));
        let (status, why) = call(&app, Method::POST, &path, &admin, json!(null)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(why["error"].as_str().unwrap().contains(reason), "{why}");
        let page = get(&app, &format!("/admin/workflows/{}", id(&made)), &admin).await;
        assert!(page.body.contains("Before it can be published"));
    }
    typo["connector_id"] = json!(Uuid::new_v4());
    typo["name"] = json!("Unknown connection");
    let (status, _) = call(&app, Method::POST, "/workflow-definitions", &admin, typo).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    app.teardown().await;
}

#[tokio::test]
async fn every_starter_workflow_passes_the_checks() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (admin, token) = app.user(Role::Admin).await;
    crate::catalog_seed::run(app.pool(), admin.id)
        .await
        .unwrap();
    let all = workflow_definitions::list(app.pool(), false).await.unwrap();
    assert!(all.len() > 10);
    for workflow in &all {
        assert_eq!(check_graph(&workflow.graph), [""; 0], "{}", workflow.name);
        assert!(
            workflow.seeded && workflow.is_published,
            "{}",
            workflow.name
        );
    }

    // One an admin has edited is theirs: loading again leaves it alone.
    let item = &catalog::list(app.pool(), true).await.unwrap()[0];
    let path = format!("/workflow-definitions/{}", item.workflow_definition_id);
    let mut draft = ok(
        &app,
        Method::POST,
        &format!("{path}/draft"),
        &token,
        json!(null),
    )
    .await;
    draft["graph"]["steps"][0]["label"] = json!("Our own wording");
    let path = format!("/workflow-definitions/{}", id(&draft));
    ok(&app, Method::PUT, &path, &token, draft).await;
    ok(
        &app,
        Method::POST,
        &format!("{path}/publish"),
        &token,
        json!(null),
    )
    .await;
    sqlx::query("UPDATE service_catalog_items SET seed_revision = 0")
        .execute(app.pool())
        .await
        .unwrap();
    crate::catalog_seed::run(app.pool(), admin.id)
        .await
        .unwrap();
    let kept = used_by(&app, item).await;
    assert_eq!(kept.graph.steps[0].label, "Our own wording");
    app.teardown().await;
}

#[tokio::test]
async fn a_corrected_mapping_reaches_later_versions_with_the_same_mistake() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let (_, requester) = app.user(Role::Requester).await;
    let new = workflow("Chairs", "What?", "wrong");
    let v1 = id(&ok(&app, Method::POST, "/workflow-definitions", &admin, new).await);
    let path = |id: &str, action: &str| format!("/workflow-definitions/{id}{action}");
    ok(
        &app,
        Method::POST,
        &path(&v1, "/publish"),
        &admin,
        json!(null),
    )
    .await;
    let item = service(&app, &admin, &v1).await;
    app.set_mock(Mock::Refuses);
    let instance = start(&app, &item, &requester).await;
    answer(&app, instance, &requester).await;
    app.deliver().await;

    let v2 = ok(
        &app,
        Method::POST,
        &path(&v1, "/draft"),
        &admin,
        json!(null),
    )
    .await;
    ok(
        &app,
        Method::POST,
        &path(&id(&v2), "/publish"),
        &admin,
        json!(null),
    )
    .await;
    let v3 = id(&ok(
        &app,
        Method::POST,
        &path(&v1, "/draft"),
        &admin,
        json!(null),
    )
    .await);
    let mut own = workflow("", "What?", "its own");
    own["revision"] = json!(0);
    ok(&app, Method::PUT, &path(&v3, ""), &admin, own).await;

    app.set_mock(Mock::Up);
    let failed = ticket(&app, instance).await;
    let page = post(
        &app,
        &format!("/admin/dispatch/{}/resend", failed.id),
        &admin,
        &[
            ("target_system", "webhook"),
            ("field_mapping_json", r#"{"summary": "right"}"#),
            ("save_to_workflow", "true"),
        ],
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let summaries: Vec<String> = workflow_definitions::versions(app.pool(), "Chairs")
        .await
        .unwrap()
        .iter()
        .map(|v| v.field_mapping.as_ref().unwrap().0["summary"].clone())
        .collect();
    assert_eq!(summaries, ["its own", "right", "right"]);
    let ticket = tickets::get_by_id(app.pool(), failed.id).await.unwrap();
    assert_eq!(
        ticket.unwrap().rendered_payload_json.unwrap()["summary"],
        "right"
    );
    app.teardown().await;
}

#[tokio::test]
async fn a_ticket_can_be_previewed_and_tried_before_publishing() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (user, admin) = app.user(Role::Admin).await;
    let mut draft = workflow(
        "Chairs",
        "What?",
        "{{ answers.need }} for {{ requester.email }}",
    );
    draft["target_system"] = json!("jira");
    let preview = "/workflow-definitions/preview";
    let seen = ok(&app, Method::POST, preview, &admin, draft.clone()).await;
    assert_eq!(
        seen["payload"]["summary"],
        format!("Sample: What? for {}", user.email)
    );
    assert!(seen["payload"].to_string().contains("Sample: What?"));
    assert_eq!(
        seen["warnings"],
        json!([
            "project.key is required but blank",
            "issuetype.name is required but blank"
        ])
    );
    draft["answers"] = json!({ "need": "A stool" });
    let seen = ok(&app, Method::POST, preview, &admin, draft.clone()).await;
    assert!(
        seen["payload"]["summary"]
            .as_str()
            .unwrap()
            .starts_with("A stool")
    );
    assert_eq!(app.dispatched(), []);

    let test = "/workflow-definitions/test-ticket";
    let sent = ok(&app, Method::POST, test, &admin, draft.clone()).await;
    assert_eq!(sent["ticket_id"], "IT-1");
    let (path, body) = app.dispatched().remove(0);
    assert_eq!(path, "/rest/api/3/issue");
    let summary = body["fields"]["summary"].as_str().unwrap();
    assert!(summary.starts_with("[ServCat test] A stool"), "{summary}");
    assert!(body.to_string().contains("It can be deleted"));
    app.set_mock(Mock::Refuses);
    let (status, _) = call(&app, Method::POST, test, &admin, draft).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (tried,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM audit_log WHERE action = 'workflow_definition.test_ticket'",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(tried, 2);
    app.teardown().await;
}

/// The pages, as a browser posts them.
#[tokio::test]
async fn a_workflow_can_be_written_edited_and_published_on_the_pages() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    let fields = |question: &str| {
        let w = workflow("", question, "{{ answers.need }}");
        (w["graph"].to_string(), w["field_mapping"].to_string())
    };
    let (graph, mapping) = fields("What?");
    let mut sent = vec![
        ("name", "Chairs"),
        ("target_system", "webhook"),
        ("graph_json", graph.as_str()),
        ("field_mapping_json", mapping.as_str()),
        ("publish", "true"),
    ];
    let page = post(&app, "/admin/workflows", &admin, &sent).await;
    let at = page.location.expect(&page.body);
    assert!(at.ends_with("?done=published"), "{at}");
    let page = get(&app, &at, &admin).await;
    assert!(page.body.contains("In use"));
    // Same name again: kept on the form, with the reason.
    let page = post(&app, "/admin/workflows", &admin, &sent).await;
    assert_eq!(page.status, StatusCode::CONFLICT);
    assert!(page.body.contains("already a workflow called"));
    assert!(
        page.body.contains("&quot;entry_step_id&quot;")
            || page.body.contains("&#x22;entry_step_id")
    );

    let v1 = at.split('?').next().unwrap();
    let page = post(&app, &format!("{v1}/edit"), &admin, &[]).await;
    let editor = page.location.unwrap();
    let page = get(&app, &editor, &admin).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("draft of version 2"));
    let v2 = editor.strip_suffix("/edit").unwrap();
    let (graph, _) = fields("Which chair?");
    sent[2].1 = &graph;
    sent.pop();
    let save = format!("{v2}/save");
    sent.push(("revision", "0"));
    let page = post(&app, &save, &admin, &sent).await;
    assert_eq!(page.location.unwrap(), format!("{v2}?done=saved"));
    let page = post(&app, &save, &admin, &sent).await;
    assert_eq!(page.status, StatusCode::CONFLICT);
    let page = get(&app, v2, &admin).await;
    assert!(page.body.contains("Changes since version 1"));
    assert!(page.body.contains("<del>What?</del>"));
    let page = post(&app, &format!("{v2}/publish"), &admin, &[]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    // The old version's editor leads back to its page.
    let page = get(&app, &format!("{v1}/edit"), &admin).await;
    assert_eq!(page.location.unwrap(), v1);

    let page = post(&app, "/admin/workflows/preview", &admin, &sent).await;
    let seen: JsonValue = serde_json::from_str(&page.body).unwrap();
    assert_eq!(seen["payload"]["summary"], "Sample: Which chair?");
    for path in ["/admin/workflows", "/admin/workflows/new"] {
        assert_eq!(get(&app, path, &admin).await.status, StatusCode::OK);
    }
    app.teardown().await;
}
