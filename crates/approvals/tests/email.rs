//! The emails people get, as a mail server receives them.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use servcat_approvals::{
    ApprovalNotifier, DispatchFailureNotification, Mailer, MailerConfig, NewApprovalNotification,
    RejectionNotification, RequestUpdateNotification, SmtpNotifier, SmtpSecurity,
};
use servcat_model::{ApprovalStatus, PendingApproval, User};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
};
use uuid::Uuid;

/// Accepts mail and hands over each message as it came.
async fn mail_server() -> (u16, UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                write.write_all(b"220 test\r\n").await.unwrap();
                let mut message: Option<String> = None;
                while let Ok(Some(line)) = lines.next_line().await {
                    let reply = match (&mut message, line.as_str()) {
                        (Some(text), ".") => {
                            let _ = tx.send(std::mem::take(text));
                            message = None;
                            "250 ok"
                        }
                        (Some(text), line) => {
                            text.push_str(line);
                            text.push('\n');
                            continue;
                        }
                        (None, "DATA") => {
                            message = Some(String::new());
                            "354 go on"
                        }
                        (None, "QUIT") => "221 bye",
                        (None, _) => "250 ok",
                    };
                    if write
                        .write_all(format!("{reply}\r\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    (port, rx)
}

fn person(name: &str) -> User {
    serde_json::from_value(serde_json::json!({
        "id": Uuid::new_v4(), "email": format!("{name}@example.com"), "display_name": name,
        "department_id": null, "manager_user_id": null, "external_idp_subject": null,
        "is_active": true, "roles": [], "role": "requester", "break_glass": false,
        "job_title": null, "created_at": Utc::now(), "updated_at": Utc::now(),
    }))
    .unwrap()
}

fn mailer(port: u16, base_url: Option<&str>) -> Mailer {
    Mailer::new(MailerConfig {
        host: "127.0.0.1".into(),
        port: Some(port),
        security: SmtpSecurity::None,
        username: None,
        password: None,
        from_address: "servcat@example.com".into(),
        from_name: Some("ServCat".into()),
        app_base_url: base_url.map(Into::into),
    })
    .unwrap()
}

#[tokio::test]
async fn each_email_says_what_it_should() {
    let (port, mut inbox) = mail_server().await;
    let notifier = SmtpNotifier::new(Arc::new(mailer(port, Some("https://servcat.example/"))));
    let (rae, max) = (person("Rae"), person("Max"));
    let approval = PendingApproval {
        id: Uuid::new_v4(),
        workflow_instance_id: Uuid::new_v4(),
        step_id: "ok".into(),
        chain_step_id: None,
        approver_user_id: max.id,
        status: ApprovalStatus::Pending,
        comment: None,
        decided_by_user_id: None,
        decided_at: None,
        expires_at: Some(Utc.with_ymd_and_hms(2026, 7, 2, 1, 30, 0).unwrap()),
        created_at: Utc::now(),
    };
    for reminder in [false, true] {
        notifier
            .notify_new_approval(&NewApprovalNotification {
                approval: &approval,
                approver: &max,
                requester: &rae,
                catalog_item_name: "Laptop",
                org_timezone: "America/Chicago",
                reminder,
            })
            .await;
    }
    let first = inbox.recv().await.unwrap();
    for part in [
        "To: Max@example.com",
        "From: ServCat <servcat@example.com>",
        "Subject: Approval needed: Laptop",
        "Rae requested \"Laptop\"",
        // Still the first of July in Texas.
        "2026-07-01",
        "https://servcat.example/approvals",
    ] {
        assert!(first.contains(part), "{part}\n{first}");
    }
    let second = inbox.recv().await.unwrap();
    assert!(
        second.contains("Subject: Approval reminder: Laptop"),
        "{second}"
    );

    notifier
        .notify_rejected(&RejectionNotification {
            requester: &rae,
            catalog_item_name: "Laptop",
            step_label: "Manager",
            rejected_by: "Max",
            reason: "Too soon",
        })
        .await;
    let text = inbox.recv().await.unwrap();
    assert!(text.contains("at the Manager step by Max"), "{text}");
    assert!(text.contains("Reason: Too soon"), "{text}");

    let failures = ["one".to_string(), "two".to_string()];
    notifier
        .notify_dispatch_failed(&DispatchFailureNotification {
            admin: &max,
            failures: &failures,
        })
        .await;
    let text = inbox.recv().await.unwrap();
    assert!(text.contains("2 requests couldn't be sent"), "{text}");
    assert!(text.contains("- one\n- two"), "{text}");
}

#[tokio::test]
async fn a_name_or_subject_cant_add_headers() {
    let (port, mut inbox) = mail_server().await;
    let notifier = SmtpNotifier::new(Arc::new(mailer(port, None)));
    let rae = person("Rae");
    notifier
        .notify_request_update(&RequestUpdateNotification {
            recipient: &rae,
            subject: "New comment: Laptop\r\nBcc: everyone@example.com".into(),
            body: "Hello\n.\nQUIT\n".into(),
            path: "/requests/1".into(),
        })
        .await;
    // Either refused outright, or sent without a header of its own.
    inbox.close();
    if let Some(text) = inbox.recv().await {
        assert!(!text.lines().any(|l| l.starts_with("Bcc:")), "{text}");
        assert!(text.contains("QUIT"), "the whole body arrived\n{text}");
    }
}

#[tokio::test]
async fn a_mail_server_that_is_down_doesnt_stop_anything() {
    let notifier = SmtpNotifier::new(Arc::new(mailer(9, None)));
    let rae = person("Rae");
    notifier
        .notify_request_update(&RequestUpdateNotification {
            recipient: &rae,
            subject: "x".into(),
            body: "x".into(),
            path: "/".into(),
        })
        .await;
}
