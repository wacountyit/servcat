//! Webhooks from ticketing systems. Jira's and Freshservice's only say
//! which ticket to look at: `status_sync` then asks the system itself. The
//! generic webhook target has nothing to ask, so its receiver reports the
//! status here, and that has to be signed.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::post,
};
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use servcat_db::repositories::tickets;
use servcat_model::{DispatchStatus, TargetSystem, TicketProgress, TicketState, Timestamp};
use sha2::Sha256;
use uuid::Uuid;

use crate::{connections, error::ApiError, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/hooks/{target}", post(receive))
        .route("/hooks/connections/{id}", post(receive_for_connection))
}

async fn receive(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<JsonValue>), ApiError> {
    let target = target.parse::<TargetSystem>().ok();
    let secret = target.and_then(|t| state.connectors.hook_secret(t, None));
    handle(&state, target.zip(secret), None, &headers, &body).await
}

/// For a connection set up in the admin pages, each with its own secret.
async fn receive_for_connection(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<JsonValue>), ApiError> {
    let known = connections::get(&state, id)
        .ok()
        .and_then(|connection| Some((connection.target, connection.hook_secret()?.to_string())));
    handle(&state, known, Some(id), &headers, &body).await
}

async fn handle(
    state: &AppState,
    known: Option<(TargetSystem, String)>,
    connector_id: Option<Uuid>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(StatusCode, Json<JsonValue>), ApiError> {
    let (target, secret) =
        known.ok_or_else(|| ApiError::NotFound("no webhook is set up here".into()))?;
    // Freshservice can send a header but can't sign.
    let trusted = is_signed(headers, body, &secret)
        || (target == TargetSystem::Freshservice && has_token(headers, &secret));
    if !trusted {
        tracing::warn!(%target, "webhook refused: missing or wrong signature");
        return Err(ApiError::Unauthorized);
    }
    let body: JsonValue = serde_json::from_slice(body)
        .map_err(|_| ApiError::BadRequest("the body is not JSON".into()))?;

    let known = match target {
        TargetSystem::Webhook => report(state, connector_id, body).await?,
        _ => match ticket_id(target, &body) {
            Some(id) => {
                tickets::request_status_check(&state.pool, target, connector_id, &id).await? > 0
            }
            None => {
                tracing::warn!(%target, "webhook named no ticket");
                false
            }
        },
    };
    // Not an error: they'll also tell us about tickets that aren't ours.
    Ok((StatusCode::OK, Json(json!({ "known_ticket": known }))))
}

fn mac(secret: &str, data: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length works");
    mac.update(data);
    mac
}

/// `X-Hub-Signature: sha256=<hex>`, the way Jira does it.
fn is_signed(headers: &HeaderMap, body: &[u8], secret: &str) -> bool {
    headers
        .get("x-hub-signature")
        .and_then(|v| v.to_str().ok()?.strip_prefix("sha256="))
        .and_then(|signature| hex::decode(signature).ok())
        .is_some_and(|signature| mac(secret, body).verify_slice(&signature).is_ok())
}

fn has_token(headers: &HeaderMap, secret: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "))
        .is_some_and(|token| {
            // Compared as digests, so timing says nothing about the secret.
            let expected = mac(secret, secret.as_bytes()).finalize().into_bytes();
            mac(secret, token.trim().as_bytes())
                .verify_slice(&expected)
                .is_ok()
        })
}

fn ticket_id(target: TargetSystem, body: &JsonValue) -> Option<String> {
    if target == TargetSystem::Jira {
        return body.pointer("/issue/key")?.as_str().map(str::to_string);
    }
    // What a Freshservice webhook contains is up to whoever sets it up, and
    // its own placeholder for the id gives something like "#INC-42".
    let id = [
        "/ticket_id",
        "/freshdesk_webhook/ticket_id",
        "/freshservice_webhook/ticket_id",
        "/ticket/id",
    ]
    .iter()
    .find_map(|path| body.pointer(path))?;
    let id = id.as_str().map_or_else(|| id.to_string(), str::to_string);
    let digits = id.rsplit(|c: char| !c.is_ascii_digit()).next()?;
    (!digits.is_empty()).then(|| digits.to_string())
}

#[derive(Deserialize)]
struct StatusReport {
    /// The `Idempotency-Key` the ticket was sent with.
    reference: Option<String>,
    /// Or the `id` the receiver answered with.
    ticket_id: Option<String>,
    status: TicketProgress,
    /// What to show people instead of the plain status.
    status_name: Option<String>,
    /// When it changed. Required, so an old report can't be replayed.
    updated_at: Timestamp,
}

async fn report(
    state: &AppState,
    connector_id: Option<Uuid>,
    body: JsonValue,
) -> Result<bool, ApiError> {
    let report: StatusReport = serde_json::from_value(body)
        .map_err(|err| ApiError::BadRequest(format!("not a status report: {err}")))?;
    if report.updated_at > Utc::now() + chrono::Duration::minutes(5) {
        return Err(ApiError::BadRequest("updated_at is in the future".into()));
    }
    let ticket = match (&report.reference, &report.ticket_id) {
        (Some(reference), _) => match reference
            .strip_prefix("servcat-")
            .and_then(|id| id.parse::<Uuid>().ok())
        {
            Some(id) => tickets::get_by_id(&state.pool, id).await?,
            None => None,
        },
        (None, Some(id)) => {
            tickets::get_sent_by_external_id(&state.pool, TargetSystem::Webhook, connector_id, id)
                .await?
        }
        (None, None) => {
            return Err(ApiError::BadRequest(
                "reference or ticket_id is required".into(),
            ));
        }
    };
    let Some(ticket) = ticket.filter(|t| {
        t.target_system == Some(TargetSystem::Webhook)
            && t.connector_id == connector_id
            && t.dispatch_status == DispatchStatus::Sent
    }) else {
        return Ok(false);
    };
    let found = TicketState {
        progress: report.status,
        name: report.status_name.filter(|n| !n.trim().is_empty()),
        updated_at: Some(report.updated_at),
    };
    tickets::apply_state(&state.pool, ticket.id, &found, true).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example from Atlassian's webhook documentation.
    #[test]
    fn signatures_match_jiras() {
        let mut headers = HeaderMap::new();
        let secret = "It's a Secret to Everybody";
        assert!(!is_signed(&headers, b"Hello World!", secret));
        headers.insert(
            "x-hub-signature",
            "sha256=a4771c39fbe90f317c7824e83ddef3caae9cb3d976c214ace1f2937e133263c9"
                .parse()
                .unwrap(),
        );
        assert!(is_signed(&headers, b"Hello World!", secret));
        assert!(!is_signed(&headers, b"Hello World?", secret));
        assert!(!is_signed(&headers, b"Hello World!", "another secret"));
    }

    #[test]
    fn freshservice_ids_come_in_several_shapes() {
        for body in [
            json!({ "ticket_id": 42 }),
            json!({ "ticket_id": "#INC-42" }),
            json!({ "freshdesk_webhook": { "ticket_id": "42" } }),
        ] {
            let id = ticket_id(TargetSystem::Freshservice, &body);
            assert_eq!(id.as_deref(), Some("42"), "{body}");
        }
        for body in [json!({}), json!({ "ticket_id": "INC" }), json!([])] {
            assert_eq!(ticket_id(TargetSystem::Freshservice, &body), None, "{body}");
        }
    }
}
