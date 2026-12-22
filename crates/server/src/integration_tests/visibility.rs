//! Services shown only to some departments or roles.

use axum::http::{Method, StatusCode};
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::departments;
use servcat_model::{NewDepartment, Role, ServiceKind};
use uuid::Uuid;

use super::{
    authoring::{call, ok},
    harness::TestApp,
    lifecycle::{get, post},
};

async fn department(app: &TestApp, name: &str, parent: Option<Uuid>) -> Uuid {
    let new = NewDepartment {
        name: name.into(),
        parent_department_id: parent,
    };
    departments::create(app.pool(), &new).await.unwrap().id
}

#[tokio::test]
async fn a_restricted_service_is_hidden_everywhere_from_everyone_else() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let item = app
        .item_with_workflow(ServiceKind::Request, vec![], None)
        .await;
    app.checklist(&item).await;
    let clerk = department(&app, "Clerk", None).await;
    let records = department(&app, "Records", Some(clerk)).await;
    let roads = department(&app, "Roads", None).await;
    let person =
        async |roles: &[Role], department| app.user_with(roles, department, None, "P").await.1;
    let admin = person(&[Role::Admin], None).await;
    let agent = person(&[Role::Agent], None).await;
    let inside = person(&[], Some(clerk)).await;
    let beneath = person(&[], Some(records)).await;
    let outside = person(&[], Some(roads)).await;
    let approver = person(&[Role::Approver], Some(roads)).await;
    let nowhere = person(&[], None).await;

    let sees = async |token: &str| {
        let list = ok(&app, Method::GET, "/catalog", token, json!(null)).await;
        let listed = !list.as_array().unwrap().is_empty();
        let page = get(&app, "/catalog", token).await;
        assert_eq!(page.body.contains(&item.id.to_string()), listed);
        let want = if listed {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        let page = get(&app, &format!("/catalog/{}", item.id), token).await;
        assert_eq!(page.status, want);
        for path in ["checklist", "approval-steps"] {
            let path = format!("/catalog/{}/{path}", item.id);
            let (code, _) = call(&app, Method::GET, &path, token, json!(null)).await;
            assert_eq!(code, want, "{path}");
        }
        let body = json!({ "catalog_item_id": item.id });
        let (code, why) = call(&app, Method::POST, "/instances", token, body).await;
        assert_eq!(code == StatusCode::NOT_FOUND, !listed, "{why}");
        listed
    };
    assert!(sees(&outside).await);

    let path = format!("/catalog/{}/visibility", item.id);
    let set = async |audience: JsonValue| call(&app, Method::PUT, &path, &admin, audience).await.0;
    let only = json!({ "department_ids": [clerk], "roles": ["approver"] });
    assert_eq!(set(only.clone()).await, StatusCode::OK);
    let saved = ok(&app, Method::GET, &path, &admin, json!(null)).await;
    assert_eq!(saved, only);
    for (token, want) in [
        (&admin, true),
        (&agent, true),
        (&inside, true),
        (&beneath, true),
        (&approver, true),
        (&outside, false),
        (&nowhere, false),
    ] {
        assert_eq!(sees(token).await, want);
    }

    for bad in [
        json!({ "department_ids": [], "roles": [] }),
        json!({ "department_ids": [Uuid::new_v4()], "roles": [] }),
    ] {
        assert_eq!(set(bad).await, StatusCode::BAD_REQUEST);
    }

    // Deleting the department it was for doesn't open it to all.
    let only = json!({ "department_ids": [roads], "roles": [] });
    assert_eq!(set(only).await, StatusCode::OK);
    assert!(sees(&outside).await);
    sqlx::query("UPDATE users SET department_id = NULL WHERE department_id = ?")
        .bind(roads)
        .execute(app.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM departments WHERE id = ?")
        .bind(roads)
        .execute(app.pool())
        .await
        .unwrap();
    assert!(!sees(&outside).await);
    assert!(!sees(&inside).await);
    let edit = format!("/admin/catalog/{}/edit", item.id);
    let page = get(&app, &edit, &admin).await;
    assert!(
        page.body
            .contains("Only admins and agents can see this now")
    );

    // From the page.
    let action = format!("/admin/catalog/{}/visibility", item.id);
    let page = post(&app, &action, &admin, &[("restricted", "true")]).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    let records = records.to_string();
    let fields = [("restricted", "true"), ("department", records.as_str())];
    let page = post(&app, &action, &admin, &fields).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert!(sees(&beneath).await && !sees(&inside).await);
    post(&app, &action, &admin, &[("restricted", "false")]).await;
    assert!(sees(&nowhere).await);
    app.teardown().await;
}
