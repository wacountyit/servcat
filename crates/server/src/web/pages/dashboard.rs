use askama::Template;
use axum::response::Response;
use servcat_db::repositories::instances;
use servcat_model::{RequestFilter, RequestState};

use crate::state::AppState;
use crate::web::{
    layout::Layout,
    render::{WebError, html},
    session::WebUser,
};
use axum::extract::State;

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    layout: Layout,
    open_request_count: i64,
    needs_reply_count: i64,
    pending_approval_count: i64,
}

pub async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    let layout = Layout::load(&state, &user, "dashboard").await?;

    let mine = |state| RequestFilter {
        requester: Some(user.id),
        state: Some(state),
        ..Default::default()
    };
    let open_request_count = instances::count(&state.pool, &mine(RequestState::Open)).await?;
    let needs_reply_count = instances::count(&state.pool, &mine(RequestState::NeedsReply)).await?;
    let pending_approval_count = layout.pending_approvals;

    Ok(html(DashboardTemplate {
        layout,
        open_request_count,
        needs_reply_count,
        pending_approval_count,
    }))
}
