use std::collections::{BTreeSet, HashMap};

use askama::Template;
use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use servcat_db::{
    DbError, Pool,
    repositories::{
        audit, audit_chain::Problem, catalog, departments, org_settings, users,
        workflow_definitions,
    },
};
use servcat_model::{AuditFilter, AuditLogEntry, Timestamp, User};
use uuid::Uuid;

use crate::{
    audit_check,
    audit_trail::{self, AuditQuery, Entity},
    error::ApiError,
    state::AppState,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
    workflow_ops,
};

use super::require_admin;

const PAGE_SIZE: i64 = 50;
const EXPORT_BATCH: i64 = 1000;
/// Longer values are cut on the page; the CSV and the API have them whole.
const MAX_VALUE_CHARS: usize = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/audit-log", get(list))
        .route("/admin/audit-log.csv", get(export))
        .route("/admin/audit-log/check", get(check))
}

/// One row as the template actually renders it, so the template only ever
/// does field access, never a method call Askama might pass arguments to
/// unexpectedly (see `is_selected_parent` in `admin/departments.rs`).
struct AuditRow {
    actor_label: String,
    action: String,
    entity_type: String,
    entity_name: String,
    /// Shows everything else recorded about the same thing.
    entity_link: Option<String>,
    details: Vec<Detail>,
    created_at: chrono::DateTime<chrono::Utc>,
}

struct Detail {
    label: String,
    value: String,
}

struct Choice {
    value: String,
    label: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "admin/audit_log.html")]
struct AuditLogTemplate {
    layout: Layout,
    admin_section: &'static str,
    rows: Vec<AuditRow>,
    total: i64,
    page: i64,
    total_pages: i64,
    prev_link: Option<String>,
    next_link: Option<String>,
    export_link: String,
    filtered: bool,
    query: AuditQuery,
    actors: Vec<Choice>,
    actions: Vec<Choice>,
    entity_types: Vec<Choice>,
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<i64>,
}

async fn list(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(PageQuery { page }): Query<PageQuery>,
    Query(query): Query<AuditQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let layout = Layout::load(&state, &user, "admin").await?;
    let filter = query.filter(&layout.timezone)?;

    let page = page.unwrap_or(1).max(1);
    let total = audit::count(&state.pool, &filter).await?;
    let entries = audit::list(&state.pool, &filter, page - 1, PAGE_SIZE).await?;
    let total_pages = ((total.max(0) + PAGE_SIZE - 1) / PAGE_SIZE).max(1);

    let people = users::list(&state.pool, true).await?;
    let names = names(&state.pool, &people).await?;
    let rows = entries.into_iter().map(|e| row(e, &names)).collect();

    let filters = query.encode();
    let page_link = |page: i64| match filters.as_str() {
        "" => format!("/admin/audit-log?page={page}"),
        _ => format!("/admin/audit-log?{filters}&page={page}"),
    };
    let choice = |value: String, label: String, current: &str| Choice {
        selected: value == current,
        value,
        label,
    };
    let mut actors = vec![choice(
        "system".into(),
        "System / not signed in".into(),
        &query.actor,
    )];
    actors.extend(people.iter().map(|u| {
        let label = format!("{} ({})", u.display_name, u.email);
        choice(u.id.to_string(), label, &query.actor)
    }));

    Ok(html(AuditLogTemplate {
        layout,
        admin_section: "audit-log",
        rows,
        total,
        page,
        total_pages,
        prev_link: (page > 1).then(|| page_link(page - 1)),
        next_link: (page < total_pages).then(|| page_link(page + 1)),
        export_link: format!("/admin/audit-log.csv?{filters}"),
        filtered: !filters.is_empty(),
        actors,
        actions: action_groups(audit::actions(&state.pool).await?)
            .into_iter()
            .map(|a| choice(a.clone(), a, &query.action))
            .collect(),
        entity_types: audit::entity_types(&state.pool)
            .await?
            .into_iter()
            .map(|t| choice(t.clone(), t, &query.entity_type))
            .collect(),
        query,
    }))
}

/// The recorded actions, each group preceded by a `group.*` for all of it.
fn action_groups(actions: Vec<String>) -> Vec<String> {
    let groups: BTreeSet<String> = actions
        .iter()
        .filter_map(|a| a.split_once('.'))
        .map(|(group, _)| format!("{group}.*"))
        .collect();
    // '*' sorts before every letter, so each group lands above its members.
    groups
        .into_iter()
        .chain(actions)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// What the ids that turn up in entries are called today.
async fn names(pool: &Pool, people: &[User]) -> Result<HashMap<String, String>, ApiError> {
    let mut names = HashMap::new();
    for user in people {
        names.insert(user.id.to_string(), user.display_name.clone());
    }
    for department in departments::list(pool).await? {
        names.insert(department.id.to_string(), department.name);
    }
    for item in catalog::list(pool, true).await? {
        names.insert(item.id.to_string(), item.name);
    }
    for definition in workflow_definitions::list(pool, false).await? {
        names.insert(
            definition.id.to_string(),
            workflow_ops::versioned_name(&definition),
        );
    }
    Ok(names)
}

fn actor_label(entry: &AuditLogEntry, names: &HashMap<String, String>) -> String {
    match entry.actor_user_id {
        Some(id) => names
            .get(&id.to_string())
            .cloned()
            .unwrap_or_else(|| "(removed user)".into()),
        None if entry.action.starts_with("auth.") => "Not signed in".into(),
        None => "System".into(),
    }
}

fn row(entry: AuditLogEntry, names: &HashMap<String, String>) -> AuditRow {
    let actor_label = actor_label(&entry, names);
    let mut metadata = match entry.metadata_json {
        Some(JsonValue::Object(map)) => map,
        _ => Default::default(),
    };
    let stored_name = metadata
        .remove("name")
        .and_then(|n| n.as_str().map(str::to_string));
    let entity_name = stored_name
        .or_else(|| names.get(entry.entity_id.as_ref()?).cloned())
        .or_else(|| entry.entity_id.clone())
        .unwrap_or_default();

    let mut details = Vec::new();
    if let Some(JsonValue::Object(changes)) = metadata.remove("changes") {
        for (label, change) in changes {
            let value = format!(
                "{} \u{2192} {}",
                display(&change["from"], names),
                display(&change["to"], names)
            );
            details.push(Detail { label, value });
        }
    }
    if let Some(JsonValue::Object(client)) = metadata.remove("client") {
        metadata.extend(client);
    }
    for (label, value) in metadata.iter().filter(|(_, v)| !v.is_null()) {
        details.push(Detail {
            label: label.clone(),
            value: display(value, names),
        });
    }

    AuditRow {
        actor_label,
        action: entry.action,
        entity_type: entry.entity_type,
        entity_name,
        entity_link: entry.entity_id.map(|id| {
            let query = AuditQuery {
                entity_id: id,
                ..Default::default()
            };
            format!("/admin/audit-log?{}", query.encode())
        }),
        details,
        created_at: entry.created_at,
    }
}

fn display(value: &JsonValue, names: &HashMap<String, String>) -> String {
    let text = match value {
        JsonValue::Null => "(none)".into(),
        JsonValue::String(s) if s.is_empty() => "(blank)".into(),
        JsonValue::String(s) => names.get(s).cloned().unwrap_or_else(|| s.clone()),
        other => other.to_string(),
    };
    if text.chars().count() > MAX_VALUE_CHARS {
        let cut: String = text.chars().take(MAX_VALUE_CHARS).collect();
        format!("{cut}\u{2026}")
    } else {
        text
    }
}

#[derive(Template)]
#[template(path = "admin/audit_check.html")]
struct AuditCheckTemplate {
    layout: Layout,
    admin_section: &'static str,
    checked: i64,
    oldest_removed: i64,
    problem_count: i64,
    problems: Vec<String>,
    unlisted: i64,
    /// The oldest entries all fail, which looks like a changed key rather
    /// than that many separate edits.
    wrong_key: bool,
    latest_entry: i64,
    fingerprint: String,
}

async fn check(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let report = audit_check::run(&state).await?;
    let mut layout = Layout::load(&state, &user, "admin").await?;
    layout.audit_problem = false; // The page itself says so.
    let problems: Vec<String> = report
        .problems
        .iter()
        .map(|p| describe(p, &layout.timezone))
        .collect();
    let sample = report.checked.min(10);
    let wrong_key = sample > 1
        && (1..=sample).all(|n| {
            let expected = report.oldest_removed + n;
            matches!(report.problems.get(n as usize - 1),
                Some(Problem::Altered { seq, .. }) if *seq == expected)
        });
    let (latest_entry, fingerprint) = report.latest.map(|l| (l.seq, l.hash)).unwrap_or_default();
    Ok(html(AuditCheckTemplate {
        layout,
        admin_section: "audit-log",
        checked: report.checked,
        oldest_removed: report.oldest_removed,
        problem_count: report.problem_count,
        unlisted: report.problem_count - problems.len() as i64,
        wrong_key,
        problems,
        latest_entry,
        fingerprint,
    }))
}

fn describe(problem: &Problem, tz: &str) -> String {
    match problem {
        Problem::Altered {
            seq,
            action,
            created_at,
        } => format!(
            "Entry {seq} ({action}, {}) isn't what was recorded.",
            crate::timezone::format_local(created_at, tz)
        ),
        Problem::Missing { from, to } if from == to => format!("Entry {from} is missing."),
        Problem::Missing { from, to } => format!("Entries {from} to {to} are missing."),
        Problem::Added { count: 1 } => "1 entry was added by something else.".into(),
        Problem::Added { count } => format!("{count} entries were added by something else."),
        Problem::Rewritten { seq } => format!(
            "Entry {seq} was there at an earlier check, and has since been removed or replaced."
        ),
    }
}

/// Everything matching the filters, streamed so that size isn't a limit.
async fn export(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(query): Query<AuditQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let filter = query.filter(&org_settings::get(&state.pool).await?.timezone)?;
    let people = users::list(&state.pool, true).await?;
    let names = names(&state.pool, &people).await?;
    let emails = people.into_iter().map(|u| (u.id, u.email)).collect();

    audit_trail::record(
        &state.pool,
        Some(user.id),
        "audit_log.export",
        Entity {
            kind: "audit_log",
            id: None,
            name: "Audit log",
        },
        json!({ "filters": Some(query.encode()).filter(|f| !f.is_empty()) }),
    )
    .await?;

    let export = Export {
        pool: state.pool.clone(),
        filter,
        names,
        emails,
        after: None,
        finished: false,
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit-log.csv\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(futures_util::stream::try_unfold(export, next_chunk)),
    )
        .into_response())
}

struct Export {
    pool: Pool,
    filter: AuditFilter,
    names: HashMap<String, String>,
    emails: HashMap<Uuid, String>,
    /// The last entry written.
    after: Option<(Timestamp, Uuid)>,
    finished: bool,
}

async fn next_chunk(mut export: Export) -> Result<Option<(String, Export)>, DbError> {
    if export.finished {
        return Ok(None);
    }
    let entries =
        audit::list_after(&export.pool, &export.filter, export.after, EXPORT_BATCH).await?;
    let mut out = String::new();
    if export.after.is_none() {
        out.push_str(
            "time_utc,actor,actor_email,actor_id,action,entity_type,entity_id,details,entry,fingerprint\r\n",
        );
    }
    export.finished = (entries.len() as i64) < EXPORT_BATCH;
    export.after = entries.last().map(|e| (e.created_at, e.id));

    for entry in entries {
        let actor = actor_label(&entry, &export.names);
        let email = entry
            .actor_user_id
            .and_then(|id| export.emails.get(&id).cloned());
        let fields = [
            entry.created_at.to_rfc3339(),
            actor,
            email.unwrap_or_default(),
            entry
                .actor_user_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            entry.action,
            entry.entity_type,
            entry.entity_id.unwrap_or_default(),
            entry
                .metadata_json
                .map(|m| m.to_string())
                .unwrap_or_default(),
            entry.seq.map(|n| n.to_string()).unwrap_or_default(),
            entry.hash.unwrap_or_default(),
        ];
        out.push_str(&fields.map(|f| csv_field(&f)).join(","));
        out.push_str("\r\n");
    }
    Ok(Some((out, export)))
}

/// Quoted, and defused: a spreadsheet runs a cell starting with one of these
/// as a formula, and some of what's here was typed by strangers.
fn csv_field(value: &str) -> String {
    let guard = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", value.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_fields_are_quoted_and_cannot_be_formulas() {
        assert_eq!(csv_field("a,\"b\"\n"), "\"a,\"\"b\"\"\n\"");
        assert_eq!(csv_field("=HYPERLINK(1)"), "\"'=HYPERLINK(1)\"");
        assert_eq!(csv_field("@x"), "\"'@x\"");
    }

    #[test]
    fn action_groups_come_just_above_their_actions() {
        let actions = ["approval.approve", "approver_group.create", "auth.login"];
        assert_eq!(
            action_groups(actions.map(String::from).into()),
            [
                "approval.*",
                "approval.approve",
                "approver_group.*",
                "approver_group.create",
                "auth.*",
                "auth.login"
            ]
        );
    }
}
