mod approval_steps;
mod audit_log;
mod catalog;
mod checklists;
mod connections;
mod departments;
mod directory;
mod dispatch;
mod retention;
mod routing;
mod settings;
mod users;
mod workflows;

use axum::Router;
use servcat_model::User;

use crate::{error::ApiError, state::AppState, web::render::WebError};

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(users::routes())
        .merge(connections::routes())
        .merge(departments::routes())
        .merge(directory::routes())
        .merge(retention::routes())
        .merge(settings::routes())
        .merge(workflows::routes())
        .merge(catalog::routes())
        .merge(checklists::routes())
        .merge(audit_log::routes())
        .merge(approval_steps::routes())
        .merge(routing::routes())
        .merge(dispatch::routes())
}

/// Every handler in `admin::*` calls this first -- there's no router-level
/// role gate because the web UI's session middleware only establishes *who*
/// is signed in, not what they're allowed to do (same division of
/// responsibility as the JSON API's `AuthUser::require_role`).
fn require_admin(user: &User) -> Result<(), WebError> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(WebError(ApiError::Forbidden))
    }
}
