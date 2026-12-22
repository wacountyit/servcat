//! `/admin/directory`: roles from Entra ID groups, and syncing departments,
//! managers and leavers.

use std::collections::BTreeSet;

use askama::Template;
use axum::{
    Form, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{departments, directory as directory_repo};
use servcat_model::{DirectoryRoleMapping, Role, SyncStatus, User};

use crate::{
    directory::{self, plan::Plan},
    error::ApiError,
    state::AppState,
    timezone::ago,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/directory", get(show))
        .route("/admin/directory/check", post(check))
        .route("/admin/directory/apply", post(apply))
        .route("/admin/directory/turn-off", post(turn_off))
        .route("/admin/directory/departments", post(save_departments))
        .route("/admin/directory/roles", post(add_role))
        .route("/admin/directory/roles/remove", post(remove_role))
}

struct Choice {
    value: String,
    label: String,
    selected: bool,
}

struct DepartmentRow {
    name: String,
    people: usize,
    choices: Vec<Choice>,
    /// Goes nowhere yet, and nobody has said it should.
    unmatched: bool,
}

struct RoleRow {
    claim_value: String,
    role: &'static str,
    role_label: &'static str,
    description: String,
}

/// A `Plan` in sentences, before or after it was carried out.
pub struct PlanView {
    pub changes: Vec<ChangeGroup>,
    pub exceptions: Vec<String>,
    matched: usize,
    unmatched: usize,
    with_manager: usize,
    too_many: bool,
}

pub struct ChangeGroup {
    pub heading: String,
    pub lines: Vec<String>,
    /// Shown without having to open it.
    pub open: bool,
}

impl PlanView {
    fn new(plan: Plan, done: bool) -> Self {
        let tense = |before, after| if done { after } else { before };
        let from = |from: &Option<String>| from.clone().unwrap_or_else(|| "none".into());
        let mut updates = Vec::new();
        for update in &plan.update {
            let mut parts = Vec::new();
            if let Some(d) = &update.department {
                parts.push(format!("department {} \u{2192} {}", from(&d.from), d.to));
            }
            if let Some(m) = &update.manager {
                parts.push(format!("manager {} \u{2192} {}", from(&m.from), m.to));
            }
            if let Some(t) = &update.job_title {
                parts.push(format!(
                    "job title {} \u{2192} {}",
                    from(&t.from),
                    from(&t.to)
                ));
            }
            updates.push(format!("{}: {}", update.name, parts.join("; ")));
        }
        let groups = [
            (
                tense("Accounts to deactivate", "Accounts deactivated"),
                plan.deactivate
                    .iter()
                    .map(|d| format!("{} ({})", d.name, d.reason.label()))
                    .collect(),
                true,
            ),
            (
                tense("Accounts to reactivate", "Accounts reactivated"),
                plan.reactivate.iter().map(|a| a.name.clone()).collect(),
                true,
            ),
            (
                tense(
                    "Managers to add, so approvals can reach them",
                    "Managers added, so approvals can reach them",
                ),
                plan.create
                    .iter()
                    .map(|c| format!("{} ({})", c.name, c.email))
                    .collect(),
                false,
            ),
            (tense("People to update", "People updated"), updates, false),
        ];
        PlanView {
            changes: groups
                .into_iter()
                .filter(|(_, lines, _): &(_, Vec<String>, _)| !lines.is_empty())
                .map(|(heading, lines, open)| ChangeGroup {
                    heading: format!("{heading}: {}", lines.len()),
                    lines,
                    open,
                })
                .collect(),
            exceptions: plan.exceptions.iter().map(|e| e.detail.clone()).collect(),
            matched: plan.matched,
            unmatched: plan.unmatched,
            with_manager: plan.with_manager,
            too_many: plan.deactivates_too_many(),
        }
    }
}

struct RunView {
    applied: bool,
    held: bool,
    error: Option<String>,
    when: String,
    automatic: bool,
    plan: Option<PlanView>,
}

#[derive(Template)]
#[template(path = "admin/directory.html")]
struct DirectoryTemplate {
    layout: Layout,
    admin_section: &'static str,
    available: bool,
    enabled: bool,
    preview: Option<PlanView>,
    last_run: Option<RunView>,
    departments: Vec<DepartmentRow>,
    roles: Vec<RoleRow>,
    grantable: Vec<Choice>,
    message: Option<&'static str>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ShowQuery {
    done: Option<String>,
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(query): Query<ShowQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let message = match query.done.as_deref() {
        Some("applied") => Some("Done. From now on this runs by itself every 6 hours."),
        Some("off") => Some("Directory sync is off. Everyone stays as they are."),
        Some("departments") => Some("Saved. Check for changes again to see the effect."),
        Some("roles") => Some("Saved. It applies the next time each person signs in."),
        _ => None,
    };
    render(&state, &user, message, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    message: Option<&'static str>,
    error: Option<ApiError>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let status = directory::status(state).await?;
    let ours = departments::list(&state.pool).await?;

    // Mapped names stay listed even if nobody has them any more.
    let names: BTreeSet<String> = status
        .directory_departments
        .keys()
        .cloned()
        .chain(
            status
                .department_mappings
                .iter()
                .filter(|m| {
                    let name = m.directory_name.to_lowercase();
                    !status
                        .directory_departments
                        .keys()
                        .any(|k| k.to_lowercase() == name)
                })
                .map(|m| m.directory_name.clone()),
        )
        .collect();
    let department_rows = names
        .into_iter()
        .map(|name| {
            let lower = name.to_lowercase();
            let mapping = status
                .department_mappings
                .iter()
                .find(|m| m.directory_name.to_lowercase() == lower);
            let namesake = ours.iter().find(|d| d.name.trim().to_lowercase() == lower);
            let mut choices = vec![match namesake {
                Some(d) => Choice {
                    value: "same_name".into(),
                    label: format!("{} (same name)", d.name),
                    selected: mapping.is_none(),
                },
                None => Choice {
                    value: "same_name".into(),
                    label: "Not matched yet".into(),
                    selected: mapping.is_none(),
                },
            }];
            if namesake.is_none() {
                choices.push(Choice {
                    value: "create".into(),
                    label: "Add it as a new department".into(),
                    selected: false,
                });
            }
            choices.push(Choice {
                value: "none".into(),
                label: "Leave these people without one".into(),
                selected: mapping.is_some_and(|m| m.department_id.is_none()),
            });
            for d in ours
                .iter()
                .filter(|d| namesake.is_none_or(|same| same.id != d.id))
            {
                choices.push(Choice {
                    value: d.id.to_string(),
                    label: d.name.clone(),
                    selected: mapping.is_some_and(|m| m.department_id == Some(d.id)),
                });
            }
            DepartmentRow {
                people: status
                    .directory_departments
                    .get(&name)
                    .copied()
                    .unwrap_or(0),
                unmatched: mapping.is_none() && namesake.is_none(),
                name,
                choices,
            }
        })
        .collect();

    let code = error
        .as_ref()
        .map_or(StatusCode::OK, |err| err.status_code());
    let page = html(DirectoryTemplate {
        layout,
        admin_section: "directory",
        available: status.available,
        enabled: status.enabled,
        preview: status.preview.map(|plan| PlanView::new(plan, false)),
        last_run: status.last_run.map(|run| RunView {
            applied: run.status == SyncStatus::Applied,
            held: run.status == SyncStatus::Held,
            error: run.error,
            when: ago(&run.finished_at),
            automatic: run.automatic,
            plan: run.plan.map(|plan| PlanView::new(plan, true)),
        }),
        departments: department_rows,
        roles: status
            .role_mappings
            .into_iter()
            .map(|m| RoleRow {
                claim_value: m.claim_value,
                role: m.role_id.as_str(),
                role_label: m.role_id.label(),
                description: m.description.unwrap_or_default(),
            })
            .collect(),
        grantable: Role::GRANTABLE
            .iter()
            .map(|r| Choice {
                value: r.as_str().into(),
                label: r.label().into(),
                selected: false,
            })
            .collect(),
        message,
        error: error.map(|err| err.to_string()),
    });
    Ok((code, page).into_response())
}

/// Back to the page, with `done` or with what went wrong.
async fn finish(
    state: &AppState,
    user: &User,
    result: Result<(), ApiError>,
    done: &str,
) -> Result<Response, WebError> {
    match result {
        Ok(()) => Ok(Redirect::to(&format!("/admin/directory{done}")).into_response()),
        Err(err @ (ApiError::BadRequest(_) | ApiError::Conflict(_) | ApiError::NotFound(_))) => {
            render(state, user, None, Some(err)).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn check(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = directory::check(&state).await.map(|_| ());
    finish(&state, &user, result, "#sync").await
}

async fn apply(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = directory::apply_checked(&state, &user).await.map(|_| ());
    finish(&state, &user, result, "?done=applied").await
}

async fn turn_off(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = directory::turn_off(&state, &user).await;
    finish(&state, &user, result, "?done=off").await
}

/// The form has a `name` and a `target` for each department, in turn.
async fn save_departments(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    body: Bytes,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = async {
        let mut name = None;
        for (key, value) in url::form_urlencoded::parse(&body) {
            match (&*key, name.take()) {
                ("name", _) => name = Some(value.into_owned()),
                ("target", Some(name)) => {
                    directory::set_department(&state, &user, &name, value.parse()?).await?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;
    finish(&state, &user, result, "?done=departments").await
}

#[derive(Deserialize)]
struct RoleForm {
    claim_value: String,
    role: String,
    #[serde(default)]
    description: String,
}

impl RoleForm {
    fn role(&self) -> Result<Role, ApiError> {
        self.role
            .parse()
            .map_err(|_| ApiError::BadRequest("choose a role".into()))
    }
}

async fn add_role(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<RoleForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = async {
        let mut mappings = directory_repo::role_mappings(&state.pool).await?;
        mappings.push(DirectoryRoleMapping {
            role_id: form.role()?,
            claim_value: form.claim_value,
            description: Some(form.description),
        });
        directory::set_role_mappings(&state.pool, &user, &mappings).await?;
        Ok(())
    }
    .await;
    finish(&state, &user, result, "?done=roles").await
}

async fn remove_role(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<RoleForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = async {
        let role = form.role()?;
        let mut mappings = directory_repo::role_mappings(&state.pool).await?;
        mappings.retain(|m| m.claim_value != form.claim_value || m.role_id != role);
        directory::set_role_mappings(&state.pool, &user, &mappings).await?;
        Ok(())
    }
    .await;
    finish(&state, &user, result, "?done=roles").await
}
