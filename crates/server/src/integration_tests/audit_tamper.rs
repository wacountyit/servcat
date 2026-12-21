//! Changing the audit log directly in the database is noticed.

use axum::http::{Method, StatusCode};
use serde_json::json;
use servcat_db::repositories::{
    audit,
    audit_chain::{self, Problem, Report},
};
use servcat_model::{NewAuditLogEntry, Role};

use super::{harness::TestApp, web_flows::web};

async fn record(app: &TestApp, n: usize) {
    let entry = NewAuditLogEntry {
        actor_user_id: None,
        action: format!("test.{n}"),
        entity_type: "thing".into(),
        entity_id: n.is_multiple_of(2).then(|| n.to_string()),
        // Things that needn't survive a round trip through a JSON parser.
        metadata_json: (!n.is_multiple_of(3))
            .then(|| json!({ "z": 0.1 + 0.2, "a": "\u{e9} \u{1f600} \"q\" \\", "n": 1e300 })),
    };
    audit::record(app.pool(), &entry).await.unwrap();
}

async fn sql(app: &TestApp, statements: &str) {
    for statement in statements.split(';').filter(|s| !s.trim().is_empty()) {
        sqlx::query(statement).execute(app.pool()).await.unwrap();
    }
}

async fn verify(app: &TestApp) -> Report {
    audit_chain::verify(app.pool(), None).await.unwrap()
}

/// Problems in short: `altered 3`, `missing 4-5`, `added 1`, `rewritten 9`.
fn short(report: &Report) -> Vec<String> {
    assert_eq!(report.problem_count as usize, report.problems.len());
    report
        .problems
        .iter()
        .map(|p| match p {
            Problem::Altered { seq, .. } => format!("altered {seq}"),
            Problem::Missing { from, to } => format!("missing {from}-{to}"),
            Problem::Added { count } => format!("added {count}"),
            Problem::Rewritten { seq } => format!("rewritten {seq}"),
        })
        .collect()
}

#[tokio::test]
async fn entries_written_at_once_form_one_unbroken_chain() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let app = std::sync::Arc::new(app);
    assert_eq!(verify(&app).await.latest, None);
    let mut writers = tokio::task::JoinSet::new();
    for n in 0..60 {
        let writer = app.clone();
        writers.spawn(async move { record(&writer, n).await });
        if n % 20 == 0 {
            // Checking while they're being written raises no false alarm.
            assert!(short(&verify(&app).await).is_empty());
        }
    }
    writers.join_all().await;
    let report = verify(&app).await;
    assert!(short(&report).is_empty(), "{report:?}");
    assert_eq!(report.checked, 60);
    assert_eq!(report.latest.unwrap().seq, 60);
    std::sync::Arc::into_inner(app).unwrap().teardown().await;
}

#[tokio::test]
async fn every_kind_of_tampering_is_noticed() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    for n in 1..=10 {
        record(&app, n).await;
    }
    sql(&app, "CREATE TABLE copy AS SELECT * FROM audit_log").await;
    sql(&app, "CREATE TABLE copy_head AS SELECT * FROM audit_chain").await;

    for (tampering, expected) in [
        (
            "UPDATE audit_log SET action = 'test.x' WHERE seq = 3",
            "altered 3",
        ),
        (
            "UPDATE audit_log SET metadata_json = '{}' WHERE seq = 4",
            "altered 4",
        ),
        (
            "UPDATE audit_log SET metadata_json = NULL WHERE seq = 4",
            "altered 4",
        ),
        (
            "UPDATE audit_log SET entity_id = '99' WHERE seq = 1",
            "altered 1",
        ),
        (
            "UPDATE audit_log SET entity_type = 'thing2', entity_id = NULL WHERE seq = 2",
            "altered 2",
        ),
        (
            "UPDATE audit_log SET created_at = created_at - INTERVAL 1 DAY WHERE seq = 10",
            "altered 10",
        ),
        // Text moved from one field to the next.
        (
            "UPDATE audit_log SET action = 'test.2t', entity_type = 'hing' WHERE seq = 2",
            "altered 2",
        ),
        (
            "UPDATE audit_log SET hash = REPEAT('0', 64) WHERE seq = 5",
            "altered 5",
        ),
        (
            "UPDATE audit_log SET hash = NULL WHERE seq = 5",
            "altered 5",
        ),
        ("DELETE FROM audit_log WHERE seq = 5", "missing 5-5"),
        (
            "DELETE FROM audit_log WHERE seq IN (5, 6, 7)",
            "missing 5-7",
        ),
        ("DELETE FROM audit_log WHERE seq > 8", "missing 9-10"),
        ("DELETE FROM audit_log", "missing 1-10"),
        // Removed, and the rest renumbered to hide it.
        (
            "DELETE FROM audit_log WHERE seq = 9;
             UPDATE audit_log SET seq = 9 WHERE seq = 10;
             UPDATE audit_chain SET seq = 9",
            "altered 9",
        ),
        (
            "INSERT INTO audit_log (id, action, entity_type) VALUES ('0123456789abcdef', 'a', 'b')",
            "added 1",
        ),
        (
            "INSERT INTO audit_log (id, action, entity_type, seq) VALUES ('0123456789abcdef', 'a', 'b', 11)",
            "added 1",
        ),
        ("UPDATE audit_chain SET hash = 'x'", "altered 10"),
    ] {
        sql(&app, tampering).await;
        assert_eq!(short(&verify(&app).await), [expected], "{tampering}");
        sql(
            &app,
            "DELETE FROM audit_log; DELETE FROM audit_chain;
             INSERT INTO audit_log SELECT * FROM copy;
             INSERT INTO audit_chain SELECT * FROM copy_head",
        )
        .await;
        assert!(short(&verify(&app).await).is_empty(), "restored");
    }

    // Two entries swapped.
    sql(
        &app,
        "UPDATE audit_log SET seq = -1 WHERE seq = 3;
         UPDATE audit_log SET seq = 3 WHERE seq = 4;
         UPDATE audit_log SET seq = 4 WHERE seq = -1",
    )
    .await;
    assert_eq!(short(&verify(&app).await), ["altered 3", "altered 4"]);
    app.teardown().await;
}

#[tokio::test]
async fn a_cut_off_end_is_noticed_from_an_earlier_check_and_old_entries_may_go() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    for n in 1..=10 {
        record(&app, n).await;
    }
    let earlier = verify(&app).await.latest.unwrap();
    let check = async || {
        let report = audit_chain::verify(app.pool(), Some(&earlier))
            .await
            .unwrap();
        (short(&report), report.oldest_removed)
    };
    record(&app, 11).await;
    assert_eq!(check().await, (vec![], 0));

    // Clearing out old entries, even past the earlier check, is allowed.
    sql(&app, "DELETE FROM audit_log WHERE seq <= 4").await;
    assert_eq!(check().await, (vec![], 4));

    // The end removed, with the pointer to it wound back to match, and then
    // written over: consistent in itself, but not with the earlier check.
    sql(
        &app,
        "DELETE FROM audit_log WHERE seq > 8;
         UPDATE audit_chain SET seq = 8, hash = (SELECT hash FROM audit_log WHERE seq = 8)",
    )
    .await;
    assert!(
        short(&verify(&app).await).is_empty(),
        "invisible from inside"
    );
    assert_eq!(check().await.0, ["rewritten 10"]);
    for n in 20..25 {
        record(&app, n).await;
    }
    assert_eq!(check().await.0, ["rewritten 10"]);
    app.teardown().await;
}

#[tokio::test]
async fn entries_from_before_the_upgrade_are_protected_once() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    // More than one batch, some at the same moment.
    sql(
        &app,
        "INSERT INTO audit_log (id, action, entity_type, metadata_json, created_at)
         SELECT UNHEX(MD5(seq)), 'old', 'thing', CONCAT('{ \"n\":  ', seq, '.10 }'),
                '2026-01-01' + INTERVAL seq DIV 3 SECOND FROM seq_1_to_2500",
    )
    .await;
    crate::audit_check::start(app.pool(), &app.state.config)
        .await
        .unwrap();
    crate::audit_check::start(app.pool(), &app.state.config)
        .await
        .unwrap();
    let report = verify(&app).await;
    assert!(short(&report).is_empty(), "{report:?}");
    assert_eq!(report.checked, 2501, "and one entry saying so");
    let entries = audit::list(app.pool(), &Default::default(), 0, 2)
        .await
        .unwrap();
    assert_eq!(entries[0].action, "audit_log.protect");
    assert_eq!(
        entries[0].metadata_json.as_ref().unwrap()["existing_entries"],
        2500
    );
    assert_eq!(entries[1].seq, Some(2500), "numbered oldest first");
    app.teardown().await;
}

#[tokio::test]
async fn admins_are_told_and_can_see_what_changed() {
    let Some(app) = TestApp::setup().await else {
        return;
    };
    let (_, admin) = app.user(Role::Admin).await;
    for n in 1..=4 {
        record(&app, n).await;
    }
    let get = async |uri: &str| {
        let page = web(&app, Method::GET, uri, &admin, None, vec![]).await;
        assert_eq!(page.status, StatusCode::OK, "{uri}");
        page.body
    };
    assert!(
        get("/admin/audit-log/check")
            .await
            .contains("Checked 4 entries: no sign of tampering")
    );
    let warning = "has been changed outside ServCat";
    assert!(!get("/admin/users").await.contains(warning));

    sql(
        &app,
        "UPDATE audit_log SET action = 'innocent' WHERE seq = 2",
    )
    .await;
    let (_, body) = app
        .request(Method::GET, "/api/audit-log/check", &admin, None)
        .await;
    assert_eq!(body["problem_count"], 1, "{body}");
    assert_eq!(body["problems"][0]["kind"], "altered");
    assert_eq!(body["problems"][0]["seq"], 2);
    assert!(get("/admin/users").await.contains(warning));
    let page = get("/admin/audit-log/check").await;
    assert!(page.contains("Entry 2 (innocent"), "{page}");
    assert!(!page.contains("AUDIT_LOG_KEY"));

    // Every entry failing points at the key instead.
    sql(&app, "UPDATE audit_log SET hash = REVERSE(hash)").await;
    assert!(
        get("/admin/audit-log/check")
            .await
            .contains("AUDIT_LOG_KEY")
    );
    let csv = get("/admin/audit-log.csv").await;
    assert!(csv.lines().next().unwrap().ends_with(",entry,fingerprint"));
    app.teardown().await;
}
