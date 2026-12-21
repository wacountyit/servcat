use chrono::Duration;
use servcat_model::Timestamp;

use crate::{DbError, Pool};

/// How many failures are allowed within `window` before blocking starts.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub failures: i32,
    pub window: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    /// Go ahead. Already counted as a failure; if it is one, and it used up
    /// the allowance, `blocks_until` says how long the block it started lasts.
    Allowed {
        blocks_until: Option<Timestamp>,
    },
    Blocked {
        until: Timestamp,
    },
}

pub async fn blocked_until(
    pool: &Pool,
    id: &str,
    now: Timestamp,
) -> Result<Option<Timestamp>, DbError> {
    let until = sqlx::query_scalar(
        "SELECT blocked_until FROM login_limits WHERE id = ? AND blocked_until > ?",
    )
    .bind(id)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(until)
}

/// Counts an attempt as failed *before* its password is checked, so a burst
/// of simultaneous guesses can't all slip in ahead of the count. `block_for`
/// gives the length of a block from the number of failures over the limit.
pub async fn begin(
    pool: &Pool,
    id: &str,
    limit: Limit,
    now: Timestamp,
    block_for: fn(i32) -> Duration,
) -> Result<Attempt, DbError> {
    let mut tx = pool.begin().await?;
    // Creates the row if needed and locks it either way.
    sqlx::query(
        "INSERT INTO login_limits (id, counting_from) VALUES (?, ?) \
         ON DUPLICATE KEY UPDATE id = id",
    )
    .bind(id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let (failures, counting_from, blocked_until): (i32, Timestamp, Option<Timestamp>) =
        sqlx::query_as(
            "SELECT failures, counting_from, blocked_until FROM login_limits \
             WHERE id = ? FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(until) = blocked_until.filter(|until| *until > now) {
        return Ok(Attempt::Blocked { until });
    }
    let (failures, counting_from) = if now - counting_from > limit.window {
        (1, now)
    } else {
        (failures.saturating_add(1), counting_from)
    };
    let blocks_until =
        (failures >= limit.failures).then(|| now + block_for(failures - limit.failures));
    sqlx::query(
        "UPDATE login_limits SET failures = ?, counting_from = ?, blocked_until = ? WHERE id = ?",
    )
    .bind(failures)
    .bind(counting_from)
    .bind(blocks_until)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Attempt::Allowed { blocks_until })
}

/// Uncounts one attempt that turned out to succeed, leaving others' failures.
pub async fn forgive_one(pool: &Pool, id: &str, limit: Limit) -> Result<(), DbError> {
    // MariaDB applies these in order, so the second sees the new count.
    sqlx::query(
        "UPDATE login_limits SET failures = GREATEST(failures - 1, 0), \
         blocked_until = IF(failures < ?, NULL, blocked_until) WHERE id = ?",
    )
    .bind(limit.failures)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn clear(pool: &Pool, id: &str) -> Result<(), DbError> {
    sqlx::query("DELETE FROM login_limits WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Removes counts begun before `before` that no longer block anything.
pub async fn purge(pool: &Pool, before: Timestamp, now: Timestamp) -> Result<u64, DbError> {
    let done = sqlx::query(
        "DELETE FROM login_limits WHERE counting_from < ? \
         AND (blocked_until IS NULL OR blocked_until < ?)",
    )
    .bind(before)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}
