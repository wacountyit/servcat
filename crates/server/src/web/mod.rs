//! Server-rendered web UI (Askama templates), mounted alongside the JSON API
//! (nested under `/api`, see `crate::routes::build_router`) at the site
//! root. Authenticates browsers via httponly session cookies bridged to the
//! same JWT/refresh-token machinery the JSON API uses -- see `session`.

mod layout;
mod markdown;
mod pages;
mod paging;
mod render;
mod session;

use axum::{
    Router,
    http::header,
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};

use crate::state::AppState;

const STYLE_CSS: &str = include_str!("../../static/style.css");
const WORKFLOW_BUILDER_JS: &str = include_str!("../../static/workflow_builder.js");
const MAPPING_EDITOR_JS: &str = include_str!("../../static/mapping_editor.js");
const CATALOG_SEARCH_JS: &str = include_str!("../../static/catalog_search.js");
const SELF_HELP_JS: &str = include_str!("../../static/self_help.js");
const INTAKE_FORM_JS: &str = include_str!("../../static/intake_form.js");

pub fn routes(state: AppState) -> Router<AppState> {
    let protected = Router::new()
        .route("/", get(pages::dashboard::show))
        .merge(pages::catalog::routes())
        .merge(pages::requests::routes())
        .merge(pages::approvals::routes())
        .merge(pages::staff::routes())
        .merge(pages::account::routes())
        .merge(pages::admin::routes())
        .layer(middleware::from_fn_with_state(
            state,
            session::require_session,
        ));

    Router::new()
        .route("/static/style.css", get(style_css))
        .route("/static/workflow_builder.js", get(workflow_builder_js))
        .route(
            "/static/catalog_search.js",
            get(|| javascript(CATALOG_SEARCH_JS)),
        )
        .route(
            "/static/mapping_editor.js",
            get(|| javascript(MAPPING_EDITOR_JS)),
        )
        .route("/static/self_help.js", get(|| javascript(SELF_HELP_JS)))
        .route("/static/intake_form.js", get(|| javascript(INTAKE_FORM_JS)))
        .merge(pages::auth::routes())
        .merge(protected)
}

async fn style_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
        .into_response()
}

async fn workflow_builder_js() -> Response {
    javascript(WORKFLOW_BUILDER_JS).await
}

async fn javascript(source: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        source,
    )
        .into_response()
}
