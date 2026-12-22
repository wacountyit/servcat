//! Makes changes to the audit log made behind ServCat's back noticeable.
//!
//! Every entry is numbered and carries an HMAC of its contents and of the
//! previous entry's HMAC, so editing, removing, inserting or reordering
//! entries leaves something that doesn't add up. The key isn't in the
//! database: write access to that alone isn't enough to cover it up.
//!
//! One thing can't be seen from inside: cutting off the newest entries *and*
//! winding `audit_chain` back to match. That takes a `Checkpoint` kept
//! somewhere else to compare with.

use std::sync::OnceLock;

use chrono::{DurationRound, TimeDelta, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use servcat_model::{NewAuditLogEntry, Timestamp};
use sha2::Sha256;
use sqlx::{MySql, Transaction};
use uuid::Uuid;

use crate::{DbError, Pool};

const BATCH: i64 = 1000;
/// Problems are counted beyond this, but not listed.
const MAX_PROBLEMS: usize = 50;

type HmacSha256 = Hmac<Sha256>;

static KEY: OnceLock<Vec<u8>> = OnceLock::new();

fn hmac(key: &[u8]) -> HmacSha256 {
    HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length")
}

/// Must be called at startup, before anything is recorded.
pub fn set_key(secret: &str) {
    let mut derived = hmac(secret.as_bytes());
    derived.update(b"servcat audit log");
    let _ = KEY.set(derived.finalize().into_bytes().to_vec());
}

#[derive(sqlx::FromRow)]
struct Link {
    seq: i64,
    prev_hash: String,
    id: Uuid,
    created_at: Timestamp,
    actor_user_id: Option<Uuid>,
    action: String,
    entity_type: String,
    entity_id: Option<String>,
    /// As stored: parsing and re-serializing JSON needn't give the same text.
    metadata: Option<String>,
}

impl Link {
    fn hash(&self) -> Result<String, DbError> {
        let mut mac = hmac(KEY.get().ok_or(DbError::NoAuditKey)?);
        mac.update(&self.seq.to_be_bytes());
        mac.update(&self.created_at.timestamp_micros().to_be_bytes());
        mac.update(self.id.as_bytes());
        let actor = self.actor_user_id.map(|id| id.to_string());
        for field in [
            Some(&self.prev_hash),
            actor.as_ref(),
            Some(&self.action),
            Some(&self.entity_type),
            self.entity_id.as_ref(),
            self.metadata.as_ref(),
        ] {
            // Lengths, so that text can't be moved from one field to the next.
            match field {
                Some(text) => {
                    mac.update(&[1]);
                    mac.update(&(text.len() as u64).to_be_bytes());
                    mac.update(text.as_bytes());
                }
                None => mac.update(&[0]),
            }
        }
        Ok(hex::encode(mac.finalize().into_bytes()))
    }
}

/// The latest entry's number and hash. Later on, an entry with this number
/// must still have this hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Checkpoint {
    pub seq: i64,
    pub hash: String,
}

async fn lock_head(tx: &mut Transaction<'_, MySql>) -> Result<Checkpoint, DbError> {
    let head = sqlx::query_as("SELECT seq, hash FROM audit_chain WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut **tx)
        .await?;
    Ok(head)
}

async fn set_head(tx: &mut Transaction<'_, MySql>, head: &Checkpoint) -> Result<(), DbError> {
    sqlx::query("UPDATE audit_chain SET seq = ?, hash = ? WHERE id = 1")
        .bind(head.seq)
        .bind(&head.hash)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn append(pool: &Pool, entry: &NewAuditLogEntry) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let head = lock_head(&mut tx).await?;
    let now = Utc::now();
    let link = Link {
        seq: head.seq + 1,
        prev_hash: head.hash,
        id: Uuid::new_v4(),
        // What the column can hold.
        created_at: now
            .duration_trunc(TimeDelta::microseconds(1))
            .unwrap_or(now),
        actor_user_id: entry.actor_user_id,
        action: entry.action.clone(),
        entity_type: entry.entity_type.clone(),
        entity_id: entry.entity_id.clone(),
        metadata: entry.metadata_json.as_ref().map(|m| m.to_string()),
    };
    let hash = link.hash()?;
    sqlx::query(
        "INSERT INTO audit_log (id, actor_user_id, action, entity_type, entity_id, \
         metadata_json, created_at, seq, prev_hash, hash) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(link.id)
    .bind(link.actor_user_id)
    .bind(&link.action)
    .bind(&link.entity_type)
    .bind(&link.entity_id)
    .bind(&link.metadata)
    .bind(link.created_at)
    .bind(link.seq)
    .bind(&link.prev_hash)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;
    let seq = link.seq;
    set_head(&mut tx, &Checkpoint { seq, hash }).await?;
    tx.commit().await?;
    Ok(())
}

/// Starts the chain with whatever entries are already there. Returns how
/// many, or `None` if it was started before.
pub async fn start(pool: &Pool) -> Result<Option<i64>, DbError> {
    let mut tx = pool.begin().await?;
    let mut head = lock_head(&mut tx).await?;
    if head.seq != 0 {
        return Ok(None);
    }
    loop {
        let rows: Vec<Link> = sqlx::query_as(
            "SELECT CAST(0 AS SIGNED) AS seq, '' AS prev_hash, id, created_at, actor_user_id, \
             action, entity_type, entity_id, CAST(metadata_json AS CHAR) AS metadata \
             FROM audit_log WHERE seq IS NULL ORDER BY created_at, id LIMIT ?",
        )
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            break;
        }
        for mut link in rows {
            link.seq = head.seq + 1;
            link.prev_hash = head.hash;
            let hash = link.hash()?;
            sqlx::query("UPDATE audit_log SET seq = ?, prev_hash = ?, hash = ? WHERE id = ?")
                .bind(link.seq)
                .bind(&link.prev_hash)
                .bind(&hash)
                .bind(link.id)
                .execute(&mut *tx)
                .await?;
            head = Checkpoint {
                seq: link.seq,
                hash,
            };
        }
    }
    set_head(&mut tx, &head).await?;
    tx.commit().await?;
    Ok(Some(head.seq))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Problem {
    /// The contents aren't what was recorded.
    Altered {
        seq: i64,
        action: String,
        created_at: Timestamp,
    },
    /// Entries `from` to `to`, inclusive, are gone.
    Missing { from: i64, to: i64 },
    /// Entries that ServCat didn't write.
    Added { count: i64 },
    /// An earlier check saw a different entry with this number, or one
    /// where there's now none.
    Rewritten { seq: i64 },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub checked: i64,
    /// How many of the oldest entries are gone. Not counted as a problem,
    /// because clearing out old entries is a legitimate thing to do.
    pub oldest_removed: i64,
    pub problem_count: i64,
    /// The first of them.
    pub problems: Vec<Problem>,
    pub latest: Option<Checkpoint>,
}

impl Report {
    fn add(&mut self, problem: Problem) {
        self.problem_count += 1;
        if self.problems.len() < MAX_PROBLEMS {
            self.problems.push(problem);
        }
    }
}

#[derive(sqlx::FromRow)]
struct StoredLink {
    #[sqlx(flatten)]
    link: Link,
    hash: String,
}

/// Checks the whole log, and that it still contains `earlier`.
pub async fn verify(pool: &Pool, earlier: Option<&Checkpoint>) -> Result<Report, DbError> {
    let head: Checkpoint = sqlx::query_as("SELECT seq, hash FROM audit_chain WHERE id = 1")
        .fetch_one(pool)
        .await?;
    let mut report = Report::default();
    // The previous entry's number, hash, and whether it was all right.
    let mut last = (0, String::new(), true);
    let mut earlier_found = false;
    loop {
        let rows: Vec<StoredLink> = sqlx::query_as(
            "SELECT seq, COALESCE(prev_hash, '') AS prev_hash, COALESCE(hash, '') AS hash, id, \
             created_at, actor_user_id, action, entity_type, entity_id, \
             CAST(metadata_json AS CHAR) AS metadata \
             FROM audit_log WHERE seq > ? AND seq <= ? ORDER BY seq LIMIT ?",
        )
        .bind(last.0)
        .bind(head.seq)
        .bind(BATCH)
        .fetch_all(pool)
        .await?;
        if rows.is_empty() {
            break;
        }
        for StoredLink { link, hash } in rows {
            let gap = link.seq != last.0 + 1;
            if gap && report.checked == 0 {
                report.oldest_removed = link.seq - 1;
            } else if gap {
                report.add(Problem::Missing {
                    from: last.0 + 1,
                    to: link.seq - 1,
                });
            }
            // After a gap, or an entry already found altered, not matching
            // the one before is that one's fault.
            let follows = gap || !last.2 || link.prev_hash == last.1;
            let is_head_changed = link.seq == head.seq && hash != head.hash;
            let good = follows && !is_head_changed && link.hash()? == hash;
            if !good {
                report.add(Problem::Altered {
                    seq: link.seq,
                    action: link.action,
                    created_at: link.created_at,
                });
            }
            earlier_found |= earlier.is_some_and(|e| e.seq == link.seq && e.hash == hash);
            report.checked += 1;
            last = (link.seq, hash, good);
        }
    }
    if last.0 < head.seq {
        report.add(Problem::Missing {
            from: last.0 + 1,
            to: head.seq,
        });
    }
    if let Some(earlier) = earlier
        && !earlier_found
        && earlier.seq > report.oldest_removed
    {
        report.add(Problem::Rewritten { seq: earlier.seq });
    }
    // One statement, so that an entry being added right now isn't counted.
    let added: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log \
         WHERE seq IS NULL OR seq < 1 OR seq > (SELECT seq FROM audit_chain WHERE id = 1)",
    )
    .fetch_one(pool)
    .await?;
    if added > 0 {
        report.add(Problem::Added { count: added });
    }
    report.latest = (head.seq > 0).then_some(head);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// If this fails, every audit log out there would look tampered with.
    #[test]
    fn entries_keep_the_hash_they_were_recorded_with() {
        set_key("a-fixed-key-for-this-test-only-0123456789");
        let link = Link {
            seq: 42,
            prev_hash: "ab".repeat(32),
            id: Uuid::from_u128(7),
            created_at: Timestamp::from_timestamp_micros(1_700_000_000_123_456).unwrap(),
            actor_user_id: Some(Uuid::from_u128(9)),
            action: "user.update".into(),
            entity_type: "user".into(),
            entity_id: None,
            metadata: Some(r#"{"name": "Zoë"}"#.into()),
        };
        assert_eq!(
            link.hash().unwrap(),
            "47e1bcb0ca1a7041700a2b0d4a97d6d9a337c561e20e215cef23eff4e1a59957"
        );
    }
}
