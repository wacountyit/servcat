use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{departments, users};
use servcat_model::{
    Department, DepartmentHeadAssignment, NewDepartment, Role, UpdateDepartment, User,
};
use uuid::Uuid;

use crate::{
    admin_ops,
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
        .route("/admin/departments", get(list).post(create))
        .route("/admin/departments/{id}/update", post(update))
        .route("/admin/departments/{id}/head", post(assign_head))
        .route("/admin/departments/{id}/delete", post(delete))
}

/// Askama template filter (`{{ expr|is_selected_parent(other) }}`): a plain
/// `d.parent_department_id == Some(p.id)` in the template won't type-check
/// (Askama passes call arguments by reference regardless of the field's
/// actual type, so that'd try to construct `Some(&Uuid)` against a
/// `Uuid`-typed variant); comparing through `Option<&Uuid>` on both sides
/// sidesteps that entirely.
mod filters {
    use uuid::Uuid;

    pub fn is_selected_parent(parent: &Option<Uuid>, candidate: &Uuid) -> askama::Result<bool> {
        Ok(parent.as_ref() == Some(candidate))
    }
}

struct Person {
    id: Uuid,
    name: String,
}

struct DepartmentRow {
    department: Department,
    head_name: Option<String>,
    members: Vec<String>,
}

#[derive(Template)]
#[template(path = "admin/departments.html")]
struct DepartmentsTemplate {
    layout: Layout,
    admin_section: &'static str,
    departments: Vec<Department>,
    rows: Vec<DepartmentRow>,
    /// Active users holding the Department head role.
    head_candidates: Vec<Person>,
    active_users: Vec<Person>,
    error: Option<String>,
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
    let all_departments = departments::list(&state.pool).await?;
    let all_users = users::list(&state.pool, false).await?;
    let name_of = |id: Uuid| {
        all_users
            .iter()
            .find(|u| u.id == id)
            .map(|u| u.display_name.clone())
    };
    let rows = all_departments
        .iter()
        .map(|d| DepartmentRow {
            department: d.clone(),
            head_name: d.head_user_id.and_then(name_of),
            members: all_users
                .iter()
                .filter(|u| u.department_id == Some(d.id))
                .map(|u| u.display_name.clone())
                .collect(),
        })
        .collect();
    let person = |u: &User| Person {
        id: u.id,
        name: u.display_name.clone(),
    };
    let status = if error.is_some() {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    Ok((
        status,
        html(DepartmentsTemplate {
            layout,
            admin_section: "departments",
            departments: all_departments,
            rows,
            head_candidates: all_users
                .iter()
                .filter(|u| u.has_role(Role::DepartmentHead))
                .map(person)
                .collect(),
            active_users: all_users.iter().map(person).collect(),
            error,
        }),
    )
        .into_response())
}

#[derive(Deserialize)]
struct CreateDepartmentForm {
    name: String,
    parent_department_id: Option<String>,
}

async fn create(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<CreateDepartmentForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let parent_department_id = form
        .parent_department_id
        .filter(|s| !s.is_empty())
        .and_then(|s| Uuid::parse_str(&s).ok());
    admin_ops::create_department(
        &state.pool,
        &user,
        &NewDepartment {
            name: form.name,
            parent_department_id,
        },
    )
    .await?;
    Ok(Redirect::to("/admin/departments").into_response())
}

#[derive(Deserialize)]
struct UpdateDepartmentForm {
    name: String,
    parent_department_id: Option<String>,
}

async fn update(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<UpdateDepartmentForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let parent_department_id = form
        .parent_department_id
        .filter(|s| !s.is_empty())
        .and_then(|s| Uuid::parse_str(&s).ok());
    if parent_department_id == Some(id) {
        return render(
            &state,
            &user,
            Some("A department can't be its own parent.".into()),
        )
        .await;
    }
    admin_ops::update_department(
        &state.pool,
        &user,
        id,
        &UpdateDepartment {
            name: Some(form.name),
            parent_department_id,
        },
    )
    .await?;
    Ok(Redirect::to("/admin/departments").into_response())
}

#[derive(Deserialize)]
struct HeadForm {
    head_user_id: String,
    delegate_user_id: String,
    #[serde(default)]
    delegation_active: Option<String>,
}

async fn assign_head(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<HeadForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let assignment = DepartmentHeadAssignment {
        head_user_id: Uuid::parse_str(&form.head_user_id).ok(),
        delegate_user_id: Uuid::parse_str(&form.delegate_user_id).ok(),
        delegation_active: form.delegation_active.as_deref() == Some("true"),
    };
    match user_admin::assign_department_head(&state.pool, &user, id, &assignment).await {
        Ok(_) => Ok(Redirect::to("/admin/departments").into_response()),
        Err(ApiError::BadRequest(message)) => render(&state, &user, Some(message)).await,
        Err(err) => Err(err.into()),
    }
}

async fn delete(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    admin_ops::delete_department(&state.pool, &user, id).await?;
    Ok(Redirect::to("/admin/departments").into_response())
}
