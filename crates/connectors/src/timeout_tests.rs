//! A target system that accepts the connection and then never answers must
//! fail the dispatch rather than hang it.

use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};

use serde_json::json;

use crate::{
    ConnectorError, FreshserviceConnector, GlpiConnector, JiraConnector, TicketConnector,
    WebhookConnector,
};

/// Well over the test limits, well under "hung".
const DEADLINE: Duration = Duration::from_secs(10);

async fn assert_times_out(connector: impl TicketConnector) {
    let result = tokio::time::timeout(
        DEADLINE,
        connector.dispatch(&json!({ "summary": "x" }), "servcat-1"),
    )
    .await
    .expect("dispatch hung on an unresponsive target");
    match result {
        Err(err @ ConnectorError::Transport(_)) => {
            assert!(err.is_retryable() && err.maybe_delivered(), "{err:?}");
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
}

#[tokio::test]
async fn every_connector_times_out_on_an_unresponsive_target() {
    // Never accepted: the kernel completes the handshake, nobody replies.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    assert_times_out(JiraConnector::new(url.clone(), "a".into(), "b".into())).await;
    assert_times_out(GlpiConnector::new(url.clone(), "a".into(), "b".into())).await;
    assert_times_out(FreshserviceConnector::new(url.clone(), "a".into())).await;
    assert_times_out(WebhookConnector::new(url, None)).await;
}

/// The ticket already exists by the time the session is closed, so a hang
/// there must not turn a successful dispatch into a failure.
#[tokio::test]
async fn glpi_ticket_survives_a_hung_session_close() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut unanswered = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buf = [0u8; 8192];
            let read = stream.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..read]).into_owned();
            let body = if request.contains("/initSession") {
                r#"{"session_token":"s"}"#
            } else if request.contains("/Ticket") {
                r#"{"id":5}"#
            } else {
                unanswered.push(stream);
                continue;
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    let connector = GlpiConnector::new(url, "a".into(), "b".into());
    let result = tokio::time::timeout(
        DEADLINE,
        connector.dispatch(&json!({ "name": "x" }), "servcat-1"),
    )
    .await
    .expect("dispatch hung closing the GLPI session")
    .expect("ticket was created");
    assert_eq!(result.external_ticket_id, "5");
}
