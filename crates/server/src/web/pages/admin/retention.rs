use askama::Template;
use axum::{
    Form, Router,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use serde::Deserialize;
use servcat_db::repositories::retention as rules_repo;
use servcat_model::{HeldRequest, RetentionClass, RetentionRules, ServiceKind, User};

use crate::{
    error::ApiError,
    retention::{self, Due, Saved},
    state::AppState,
    web::{
        layout::Layout,
        pages::requests::SavedQuery,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new().route("/admin/retention", get(show).post(save))
}

struct RuleRow {
    name: &'static str,
    label: &'static str,
    since: &'static str,
    months: String,
    /// Only while asking to confirm, and only if there are any.
    due: Option<i64>,
}

#[derive(Template)]
#[template(path = "admin/retention.html")]
struct RetentionTemplate {
    layout: Layout,
    admin_section: &'static str,
    rows: Vec<RuleRow>,
    /// "3 requests": what saving would clear, once that needs confirming.
    confirm: Option<String>,
    saved: bool,
    error: Option<String>,
    held: Vec<HeldRow>,
}

struct HeldRow {
    request: HeldRequest,
    started: String,
}

/// Blank is forever.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RulesForm {
    request: String,
    troubleshooting: String,
    urgent: String,
    unsubmitted: String,
    confirm: Option<String>,
}

impl RulesForm {
    fn text(&self, class: RetentionClass) -> &str {
        match class {
            RetentionClass::Finished(ServiceKind::Request) => &self.request,
            RetentionClass::Finished(ServiceKind::Troubleshooting) => &self.troubleshooting,
            RetentionClass::Finished(ServiceKind::Urgent) => &self.urgent,
            RetentionClass::Unsubmitted => &self.unsubmitted,
        }
    }

    fn rules(&self) -> Result<RetentionRules, ApiError> {
        let mut rules = RetentionRules::default();
        for class in RetentionClass::ALL {
            let text = self.text(class).trim();
            if !text.is_empty() {
                let months = text.parse().map_err(|_| {
                    ApiError::BadRequest(format!("'{text}' is not a number of months"))
                })?;
                rules.set(class, Some(months));
            }
        }
        Ok(rules)
    }

    fn from_rules(rules: &RetentionRules) -> Self {
        let text = |months: Option<i32>| months.map(|m| m.to_string()).unwrap_or_default();
        RulesForm {
            request: text(rules.request),
            troubleshooting: text(rules.troubleshooting),
            urgent: text(rules.urgent),
            unsubmitted: text(rules.unsubmitted),
            confirm: None,
        }
    }
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(SavedQuery { saved }): Query<SavedQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let form = RulesForm::from_rules(&rules_repo::rules(&state.pool).await?);
    render(&state, &user, &form, None, saved.is_some(), None).await
}

async fn render(
    state: &AppState,
    user: &User,
    form: &RulesForm,
    due: Option<Due>,
    saved: bool,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let rows = RetentionClass::ALL
        .into_iter()
        .map(|class| {
            let (label, count) = match class {
                RetentionClass::Finished(ServiceKind::Request) => {
                    ("Ordinary requests", due.as_ref().map(|d| d.request))
                }
                RetentionClass::Finished(ServiceKind::Troubleshooting) => (
                    "Troubleshooting requests",
                    due.as_ref().map(|d| d.troubleshooting),
                ),
                RetentionClass::Finished(ServiceKind::Urgent) => {
                    ("Urgent requests", due.as_ref().map(|d| d.urgent))
                }
                RetentionClass::Unsubmitted => (
                    "Requests never submitted",
                    due.as_ref().map(|d| d.unsubmitted),
                ),
            };
            RuleRow {
                name: class.as_str(),
                label,
                since: match class {
                    RetentionClass::Unsubmitted => "months since last touched",
                    RetentionClass::Finished(_) => "months after it ended",
                },
                months: form.text(class).into(),
                due: count.filter(|n| *n > 0),
            }
        })
        .collect();
    let held = rules_repo::list_held(&state.pool)
        .await?
        .into_iter()
        .map(|request| HeldRow {
            started: layout.format_local(&request.created_at),
            request,
        })
        .collect();
    Ok(html(RetentionTemplate {
        layout,
        admin_section: "retention",
        rows,
        confirm: due.map(|d| match d.total {
            1 => "1 request".into(),
            n => format!("{n} requests"),
        }),
        saved,
        error,
        held,
    }))
}

async fn save(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<RulesForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = match form.rules() {
        Ok(rules) => retention::save(&state, &user, &rules, form.confirm.is_some()).await,
        Err(err) => Err(err),
    };
    match result {
        Ok(Saved::Done) => Ok(Redirect::to("/admin/retention?saved=1").into_response()),
        Ok(Saved::NeedsConfirming(due)) => {
            render(&state, &user, &form, Some(due), false, None).await
        }
        Err(err @ ApiError::BadRequest(_)) => {
            let error = Some(format!("Not saved: {err}."));
            render(&state, &user, &form, None, false, error).await
        }
        Err(err) => Err(err.into()),
    }
}
