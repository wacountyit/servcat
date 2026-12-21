use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use serde::{Deserialize, Serialize};
use servcat_db::repositories::{instances, org_settings};
use servcat_model::{RequestSummary, Role};

use crate::{auth::AuthUser, error::ApiError, request_ops::RequestQuery, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new().route("/staff/requests", get(list))
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<i64>,
    page_size: Option<i64>,
}

#[derive(Serialize)]
struct RequestPage {
    requests: Vec<RequestSummary>,
    total: i64,
    page: i64,
    page_size: i64,
}

async fn list(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(paging): Query<PageQuery>,
    Query(query): Query<RequestQuery>,
) -> Result<Json<RequestPage>, ApiError> {
    auth_user.require_role(&[Role::Agent, Role::Admin])?;
    let filter = query.staff_filter(&org_settings::get(&state.pool).await?.timezone)?;
    let page = paging.page.unwrap_or(1).max(1);
    let page_size = paging.page_size.unwrap_or(50).clamp(1, 200);
    Ok(Json(RequestPage {
        requests: instances::search(&state.pool, &filter, page - 1, page_size).await?,
        total: instances::count(&state.pool, &filter).await?,
        page,
        page_size,
    }))
}
