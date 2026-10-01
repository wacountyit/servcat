use askama::Template;
use axum::{
    Form, Router,
    body::Bytes,
    extract::{Path, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{audit, departments, users};
use servcat_model::{Department, NewAuditLogEntry, NewUser, Role, UpdateUser, User};
use uuid::Uuid;

use crate::{
    auth::hash_password,
    error::ApiError,
    state::AppState,
    user_admin,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/users", get(list).post(create))
        .route("/admin/users/{id}/update", post(update))
        .route("/admin/users/{id}/deactivate", post(deactivate))
}

struct RoleCheckbox {
    value: &'static str,
    label: &'static str,
    checked: bool,
}

struct UserRow {
    id: Uuid,
    email: String,
    display_name: String,
    role_labels: String,
    roles: Vec<RoleCheckbox>,
    department_id: String,
    manager_user_id: String,
    is_active: bool,
}

struct Choice {
    id: String,
    name: String,
}

#[derive(Template)]
#[template(path = "admin/users.html")]
struct UsersTemplate {
    layout: Layout,
    admin_section: &'static str,
    users: Vec<UserRow>,
    departments: Vec<Choice>,
    managers: Vec<Choice>,
    new_user_roles: Vec<RoleCheckbox>,
    current_user_id: Uuid,
    error: Option<String>,
}

fn role_checkboxes(user: Option<&User>) -> Vec<RoleCheckbox> {
    Role::GRANTABLE
        .iter()
        .map(|role| RoleCheckbox {
            value: role.as_str(),
            label: role.label(),
            checked: user.is_some_and(|u| u.has_role(*role)),
        })
        .collect()
}

async fn list(State(state): State<AppState>, WebUser(user): WebUser) -> Result<Response, WebError> {
    require_admin(&user)?;
    render(&state, &user, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let all_users = users::list(&state.pool, true).await?;
    let managers = all_users
        .iter()
        .filter(|u| u.is_active)
        .map(|u| Choice {
            id: u.id.to_string(),
            name: u.display_name.clone(),
        })
        .collect();
    let rows = all_users
        .iter()
        .map(|u| UserRow {
            id: u.id,
            email: u.email.clone(),
            display_name: u.display_name.clone(),
            role_labels: u.roles.labels(),
            roles: role_checkboxes(Some(u)),
            department_id: u.department_id.map(|d| d.to_string()).unwrap_or_default(),
            manager_user_id: u.manager_user_id.map(|m| m.to_string()).unwrap_or_default(),
            is_active: u.is_active,
        })
        .collect();
    let departments = departments::list(&state.pool)
        .await?
        .into_iter()
        .map(|d: Department| Choice {
            id: d.id.to_string(),
            name: d.name,
        })
        .collect();
    let status = if error.is_some() {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    Ok((
        status,
        html(UsersTemplate {
            layout,
            admin_section: "users",
            users: rows,
            departments,
            managers,
            new_user_roles: role_checkboxes(None),
            current_user_id: user.id,
            error,
        }),
    )
        .into_response())
}

/// The users page's forms repeat `role` (one per checked box), which
/// `axum::Form` can't collect, so both handlers parse the body by hand.
fn form_values(body: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn first<'a>(values: &'a [(String, String)], key: &str) -> &'a str {
    values
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

fn roles_in(values: &[(String, String)]) -> Result<servcat_model::RoleSet, ApiError> {
    user_admin::parse_roles(
        values
            .iter()
            .filter(|(k, _)| k == "role")
            .map(|(_, v)| v.as_str()),
    )
}

fn optional_id(value: &str) -> Option<Uuid> {
    Uuid::parse_str(value).ok()
}

async fn create(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    body: Bytes,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let values = form_values(&body);
    let roles = roles_in(&values)?;
    let password = first(&values, "password");
    if password.chars().count() < 12 {
        return render(
            &state,
            &user,
            Some("Passwords must be at least 12 characters.".into()),
        )
        .await;
    }
    let password_hash = hash_password(password)?;

    let created = users::create(
        &state.pool,
        &NewUser {
            email: first(&values, "email").trim().to_string(),
            display_name: first(&values, "display_name").trim().to_string(),
            password: None,
            external_idp_subject: None,
            department_id: optional_id(first(&values, "department_id")),
            manager_user_id: optional_id(first(&values, "manager_user_id")),
            roles: roles.granted().to_vec(),
            role: None,
        },
        Some(&password_hash),
    )
    .await?;

    audit::record(
        &state.pool,
        &NewAuditLogEntry {
            actor_user_id: Some(user.id),
            action: "user.create".into(),
            entity_type: "user".into(),
            entity_id: Some(created.id.to_string()),
            metadata_json: Some(
                serde_json::json!({ "email": created.email, "roles": created.roles }),
            ),
        },
    )
    .await?;

    Ok(Redirect::to("/admin/users").into_response())
}

async fn update(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let values = form_values(&body);
    let is_active = first(&values, "is_active") == "true";
    let department_id = optional_id(first(&values, "department_id"));
    let manager_user_id = optional_id(first(&values, "manager_user_id"));
    if manager_user_id == Some(id) {
        return render(
            &state,
            &user,
            Some("A user can't be their own manager.".into()),
        )
        .await;
    }

    let result = async {
        if !is_active {
            user_admin::ensure_can_deactivate(&state.pool, &user, id).await?;
        }
        // Role checkboxes are only on the active-user form; reactivating
        // keeps whatever roles the user already had.
        if values.iter().any(|(k, _)| k == "roles_submitted") {
            user_admin::set_roles(&state.pool, &user, id, &roles_in(&values)?).await?;
        }
        Ok::<_, ApiError>(())
    }
    .await;
    if let Err(err @ (ApiError::Conflict(_) | ApiError::BadRequest(_))) = result {
        return render(&state, &user, Some(err.to_string())).await;
    }
    result?;

    users::set_department_and_manager(&state.pool, id, department_id, manager_user_id).await?;
    let updated = users::update(
        &state.pool,
        id,
        &UpdateUser {
            is_active: Some(is_active),
            ..Default::default()
        },
    )
    .await?
    .ok_or_else(|| ApiError::NotFound("user not found".into()))?;

    audit::record(
        &state.pool,
        &NewAuditLogEntry {
            actor_user_id: Some(user.id),
            action: "user.update".into(),
            entity_type: "user".into(),
            entity_id: Some(updated.id.to_string()),
            metadata_json: Some(serde_json::json!({
                "department_id": department_id,
                "manager_user_id": manager_user_id,
                "is_active": is_active,
            })),
        },
    )
    .await?;

    Ok(Redirect::to("/admin/users").into_response())
}

#[derive(Deserialize)]
struct Empty {}

async fn deactivate(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(_): Form<Empty>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    if let Err(err @ (ApiError::Conflict(_) | ApiError::BadRequest(_))) =
        user_admin::ensure_can_deactivate(&state.pool, &user, id).await
    {
        return render(&state, &user, Some(err.to_string())).await;
    }

    users::deactivate(&state.pool, id).await?;
    crate::auth::revoke_all_sessions(&state.pool, id).await?;

    audit::record(
        &state.pool,
        &NewAuditLogEntry {
            actor_user_id: Some(user.id),
            action: "user.deactivate".into(),
            entity_type: "user".into(),
            entity_id: Some(id.to_string()),
            metadata_json: None,
        },
    )
    .await?;

    Ok(Redirect::to("/admin/users").into_response())
}
