//! Numbers for a monitoring system, in Prometheus' text format, at
//! `/metrics`. Counts and timings are this copy of the server's own; gauges
//! are read from the database when asked for, so every copy gives the same.

use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{MatchedPath, Request},
    middleware::Next,
    response::Response,
};
use servcat_db::repositories::stats;

use crate::{error::ApiError, state::AppState};

const BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 10.0, 30.0,
];

#[derive(Default, Clone)]
struct Histogram {
    /// How many fell in each bucket, not counting smaller ones.
    buckets: [u64; BUCKETS.len()],
    count: u64,
    sum: f64,
}

impl Histogram {
    fn observe(&mut self, took: Duration) {
        let seconds = took.as_secs_f64();
        if let Some(i) = BUCKETS.iter().position(|le| seconds <= *le) {
            self.buckets[i] += 1;
        }
        self.count += 1;
        self.sum += seconds;
    }

    /// `labels` as written between the braces, without `le`.
    fn write(&self, out: &mut String, name: &str, labels: &str) {
        let more = if labels.is_empty() { "" } else { "," };
        let mut running = 0;
        for (le, n) in BUCKETS.iter().zip(self.buckets) {
            running += n;
            let _ = writeln!(out, "{name}_bucket{{{labels}{more}le=\"{le}\"}} {running}");
        }
        let _ = writeln!(
            out,
            "{name}_bucket{{{labels}{more}le=\"+Inf\"}} {}",
            self.count
        );
        let braces = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{labels}}}")
        };
        let _ = writeln!(out, "{name}_sum{braces} {}", self.sum);
        let _ = writeln!(out, "{name}_count{braces} {}", self.count);
    }
}

#[derive(Default)]
struct Counts {
    /// By method, route and status.
    requests: BTreeMap<(&'static str, String, u16), u64>,
    request_time: Histogram,
    /// By ticketing system and how it went.
    attempts: BTreeMap<(&'static str, &'static str), u64>,
    attempt_time: BTreeMap<&'static str, Histogram>,
}

#[derive(Default)]
pub struct Metrics(Mutex<Counts>);

impl Metrics {
    fn request(&self, method: &'static str, route: &str, status: u16, took: Duration) {
        let mut counts = self.0.lock().unwrap();
        *counts
            .requests
            .entry((method, route.into(), status))
            .or_default() += 1;
        counts.request_time.observe(took);
    }

    /// An attempt to send a ticket. `result` is `sent`, `retry` or `failed`.
    pub fn ticket_attempt(&self, target: &'static str, result: &'static str, took: Duration) {
        let mut counts = self.0.lock().unwrap();
        *counts.attempts.entry((target, result)).or_default() += 1;
        counts.attempt_time.entry(target).or_default().observe(took);
    }

    fn write(&self, out: &mut String) {
        let counts = self.0.lock().unwrap();
        let name = "servcat_http_requests_total";
        header(out, name, "counter", "Requests answered.");
        for ((method, route, status), n) in &counts.requests {
            let _ = writeln!(
                out,
                "{name}{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {n}"
            );
        }
        let name = "servcat_http_request_duration_seconds";
        header(out, name, "histogram", "How long answering took.");
        counts.request_time.write(out, name, "");

        let name = "servcat_ticket_attempts_total";
        header(
            out,
            name,
            "counter",
            "Attempts to send a ticket: sent, retry (will be tried again) or failed (given up on).",
        );
        for ((target, result), n) in &counts.attempts {
            let _ = writeln!(out, "{name}{{target=\"{target}\",result=\"{result}\"}} {n}");
        }
        let name = "servcat_ticket_attempt_duration_seconds";
        header(
            out,
            name,
            "histogram",
            "How long the ticketing system took over each attempt.",
        );
        for (target, histogram) in &counts.attempt_time {
            histogram.write(out, name, &format!("target=\"{target}\""));
        }
    }
}

fn header(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
}

fn gauge(out: &mut String, name: &str, help: &str, value: impl std::fmt::Display) {
    header(out, name, "gauge", help);
    let _ = writeln!(out, "{name} {value}");
}

/// Counts and times every request. Paths are counted by their route, never
/// as sent: those have ids in them, and anyone can make them up.
pub async fn track(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = match request.method().as_str() {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "OPTIONS" => "OPTIONS",
        _ => "other",
    };
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("(none)".into(), |path| path.as_str().to_string());
    let started = Instant::now();
    let response = next.run(request).await;
    state.metrics.request(
        method,
        &route,
        response.status().as_u16(),
        started.elapsed(),
    );
    response
}

static STARTED: LazyLock<i64> = LazyLock::new(|| chrono::Utc::now().timestamp());

/// Notes when the server started.
pub fn start() {
    LazyLock::force(&STARTED);
}

pub async fn render(state: &AppState) -> Result<String, ApiError> {
    let now = stats::operations(&state.pool).await?;
    let mut out = String::new();
    let name = "servcat_build_info";
    header(&mut out, name, "gauge", "The version running.");
    let _ = writeln!(out, "{name}{{version=\"{}\"}} 1", env!("CARGO_PKG_VERSION"));
    gauge(
        &mut out,
        "servcat_start_time_seconds",
        "When this copy of the server started, as a Unix time.",
        *STARTED,
    );
    state.metrics.write(&mut out);

    gauge(
        &mut out,
        "servcat_tickets_queued",
        "Tickets waiting to be sent or being retried.",
        now.tickets_queued,
    );
    gauge(
        &mut out,
        "servcat_ticket_queue_oldest_seconds",
        "How long the oldest of those has waited; 0 if there are none.",
        now.oldest_ticket_seconds,
    );
    gauge(
        &mut out,
        "servcat_tickets_failed",
        "Tickets given up on, waiting for an admin.",
        now.tickets_failed,
    );
    gauge(
        &mut out,
        "servcat_comments_queued",
        "Comments waiting to be added to tickets.",
        now.comments_queued,
    );
    gauge(
        &mut out,
        "servcat_emails_queued",
        "Request emails waiting to be sent.",
        now.emails_queued,
    );
    gauge(
        &mut out,
        "servcat_approvals_pending",
        "Requests waiting for an approval.",
        now.approvals_pending,
    );
    gauge(
        &mut out,
        "servcat_approval_oldest_seconds",
        "How long the oldest of those approvals has waited; 0 if there are none.",
        now.oldest_approval_seconds,
    );
    gauge(
        &mut out,
        "servcat_requests_open",
        "Requests submitted and not finished.",
        now.requests_open,
    );
    gauge(
        &mut out,
        "servcat_audit_log_problem",
        "1 if this copy's last check found the audit log changed outside ServCat.",
        u8::from(state.audit_watch.lock().unwrap().problem_found),
    );
    let name = "servcat_db_connections";
    header(&mut out, name, "gauge", "This copy's database connections.");
    let idle = state.pool.num_idle();
    let busy = (state.pool.size() as usize).saturating_sub(idle);
    let _ = writeln!(out, "{name}{{state=\"idle\"}} {idle}");
    let _ = writeln!(out, "{name}{{state=\"busy\"}} {busy}");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_buckets_add_up() {
        let mut h = Histogram::default();
        for ms in [1, 7, 7, 400, 60_000] {
            h.observe(Duration::from_millis(ms));
        }
        let mut out = String::new();
        h.write(&mut out, "x", "target=\"jira\"");
        for line in [
            "x_bucket{target=\"jira\",le=\"0.005\"} 1",
            "x_bucket{target=\"jira\",le=\"0.01\"} 3",
            "x_bucket{target=\"jira\",le=\"0.5\"} 4",
            "x_bucket{target=\"jira\",le=\"30\"} 4",
            "x_bucket{target=\"jira\",le=\"+Inf\"} 5",
            "x_count{target=\"jira\"} 5",
        ] {
            assert!(out.lines().any(|l| l == line), "{line}\n{out}");
        }
        let mut plain = String::new();
        h.write(&mut plain, "x", "");
        assert!(plain.contains("x_bucket{le=\"0.005\"} 1"), "{plain}");
        assert!(plain.contains("\nx_count 5"), "{plain}");
    }
}
