//! Every request, for agents and admins.

use askama::Template;
use axum::{
    Router,
    extract::{Query, State},
    response::Response,
    routing::get,
};
use servcat_db::repositories::{catalog, departments, instances};
use servcat_model::RequestSummary;

use super::requests::{Choice, PageQuery, state_choices};
use crate::{
    error::ApiError,
    request_ops::RequestQuery,
    state::AppState,
    timezone::ago,
    web::{
        layout::Layout,
        paging::Pager,
        render::{WebError, html},
        session::WebUser,
    },
};

const PAGE_SIZE: i64 = 50;

pub fn routes() -> Router<AppState> {
    Router::new().route("/staff/requests", get(list))
}

struct Row {
    request: RequestSummary,
    last_activity: String,
}

#[derive(Template)]
#[template(path = "staff_requests.html")]
struct StaffRequestsTemplate {
    layout: Layout,
    rows: Vec<Row>,
    total: i64,
    pager: Pager,
    filtered: bool,
    query: RequestQuery,
    states: Vec<Choice>,
    items: Vec<Choice>,
    departments: Vec<Choice>,
}

async fn list(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(PageQuery { page }): Query<PageQuery>,
    Query(query): Query<RequestQuery>,
) -> Result<Response, WebError> {
    if !user.is_staff() {
        return Err(ApiError::Forbidden.into());
    }
    let layout = Layout::load(&state, &user, "staff").await?;
    let filter = query.staff_filter(&layout.timezone)?;
    let filters = query.encode();
    let total = instances::count(&state.pool, &filter).await?;
    let pager = Pager::new("/staff/requests", &filters, page, total, PAGE_SIZE);
    let rows = instances::search(&state.pool, &filter, pager.page - 1, PAGE_SIZE)
        .await?
        .into_iter()
        .map(|request| Row {
            last_activity: ago(&request.last_activity_at),
            request,
        })
        .collect();
    let mut items: Vec<Choice> = catalog::list(&state.pool, true)
        .await?
        .into_iter()
        .map(|i| Choice::new(i.id.to_string(), i.name, &query.item))
        .collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(html(StaffRequestsTemplate {
        layout,
        rows,
        total,
        pager,
        filtered: !filters.is_empty(),
        states: state_choices(&query.state, "in_progress", "Not submitted yet"),
        items,
        departments: departments::list(&state.pool)
            .await?
            .into_iter()
            .map(|d| Choice::new(d.id.to_string(), d.name, &query.department))
            .collect(),
        query,
    }))
}
