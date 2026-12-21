//! Which emails you get.

use askama::Template;
use axum::{
    Router,
    extract::{RawForm, State},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use servcat_db::repositories::notification_prefs;
use servcat_model::NotificationKind;

use super::requests::SavedQuery;
use crate::{
    state::AppState,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/account/notifications", get(show).post(save))
}

struct Preference {
    value: &'static str,
    label: &'static str,
    on: bool,
}

#[derive(Template)]
#[template(path = "notifications.html")]
struct NotificationsTemplate {
    layout: Layout,
    preferences: Vec<Preference>,
    /// Whether this server sends email at all.
    mail_configured: bool,
    saved: bool,
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    axum::extract::Query(SavedQuery { saved }): axum::extract::Query<SavedQuery>,
) -> Result<Response, WebError> {
    let layout = Layout::load(&state, &user, "account").await?;
    let off = notification_prefs::opted_out(&state.pool, user.id).await?;
    Ok(html(NotificationsTemplate {
        layout,
        preferences: NotificationKind::ALL
            .into_iter()
            .map(|kind| Preference {
                value: kind.as_str(),
                label: kind.label(),
                on: !off.contains(&kind),
            })
            .collect(),
        mail_configured: state.mailer.is_some(),
        saved: saved.is_some(),
    }))
}

/// A form only submits the boxes that are ticked.
async fn save(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    RawForm(form): RawForm,
) -> Result<Response, WebError> {
    let on: Vec<String> = url::form_urlencoded::parse(&form)
        .filter(|(key, _)| key == "email")
        .map(|(_, value)| value.into_owned())
        .collect();
    let off: Vec<NotificationKind> = NotificationKind::ALL
        .into_iter()
        .filter(|kind| !on.iter().any(|v| v == kind.as_str()))
        .collect();
    notification_prefs::set_opted_out(&state.pool, user.id, &off).await?;
    Ok(Redirect::to("/account/notifications?saved=1").into_response())
}
