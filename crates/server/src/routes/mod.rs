mod approvals;
mod audit_log;
mod auth;
mod catalog;
mod connections;
mod departments;
mod directory;
mod health;
mod hooks;
mod instances;
mod retention;
mod routing;
mod settings;
mod sso;
mod staff;
mod uploads;
mod users;
mod workflow_definitions;

use std::time::Duration;

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::get,
};
use tower_http::{
    cors::CorsLayer, set_header::SetResponseHeaderLayer, timeout::TimeoutLayer, trace::TraceLayer,
};

use crate::{metrics, state::AppState};

/// The JSON API. Nested under `/api` in `build_router` so it can share the
/// same origin (and therefore cookies) with the server-rendered web UI in
/// `crate::web` without any path collisions between the two -- e.g. the API's
/// `/catalog` and the web UI's page at `/catalog` used to be the same path.
fn api_router() -> Router<AppState> {
    Router::new()
        .merge(auth::routes())
        .merge(sso::routes())
        .merge(settings::routes())
        .merge(users::routes())
        .merge(connections::routes())
        .merge(departments::routes())
        .merge(directory::routes())
        .merge(catalog::routes())
        .merge(workflow_definitions::routes())
        .merge(instances::routes())
        .merge(approvals::routes())
        .merge(audit_log::routes())
        .merge(retention::routes())
        .merge(routing::routes())
        .merge(staff::routes())
        .merge(hooks::routes())
}

/// The web UI loads only its own `/static` files and `/uploads` seals. It
/// has no inline scripts, but templates do use `style` attributes, hence
/// `'unsafe-inline'` for styles alone.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; \
     object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Added to every response that doesn't already set the header itself
/// (`uploads::serve` sends a stricter policy of its own).
const SECURITY_HEADERS: [(HeaderName, &str); 4] = [
    (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::REFERRER_POLICY, "same-origin"),
];

pub fn build_router(state: AppState) -> Router {
    let cors = build_cors_layer(&state.config.cors_allowed_origins);

    let router = Router::new()
        .merge(health::routes())
        .route("/uploads/{*path}", get(uploads::serve))
        .nest("/api", api_router())
        .merge(crate::web::routes(state.clone()))
        .layer(from_fn_with_state(state.clone(), fresh_connections))
        .layer(from_fn_with_state(state.clone(), metrics::track))
        .layer(TraceLayer::new_for_http())
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(30),
        ))
        .layer(cors);

    // Outermost, so error, timeout and CORS responses get them too.
    SECURITY_HEADERS
        .into_iter()
        .fold(router, |router, (name, value)| {
            router.layer(SetResponseHeaderLayer::if_not_present(
                name,
                HeaderValue::from_static(value),
            ))
        })
        .with_state(state)
}

/// An admin's next page may come from another copy of the server than the
/// one that saved their change to a connection.
async fn fresh_connections(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if ["/admin/", "/api/admin/", "/api/workflow-definitions"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
        && let Err(err) = state.connectors.reload(&state.pool).await
    {
        tracing::error!(error = %err, "rereading ticketing connections failed");
    }
    next.run(request).await
}

/// No allowed origins configured means no cross-origin browser access at
/// all (same-origin and non-browser clients are unaffected) -- safer default
/// than an accidental wildcard.
fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    let origins: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|o| o.parse().ok())
        .collect();
    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(tower_http::cors::Any)
        .allow_headers(tower_http::cors::Any)
}
