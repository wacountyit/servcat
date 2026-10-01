use servcat_model::{
    ChecklistBypass, ChecklistEventKind, ChecklistItem, ChecklistWithItems, ReplaceChecklist,
    ServiceChecklist, Timestamp,
};
use sqlx::{MySql, Transaction, types::Json};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT_CHECKLIST: &str = "SELECT id, service_id, version, intro_text, active, created_at, \
     updated_at FROM service_checklist";

const SELECT_ITEM: &str = "SELECT id, checklist_id, position, label, help_text, required \
     FROM service_checklist_item";

const SELECT_BYPASS: &str =
    "SELECT id, checklist_id, label, reason_code FROM service_checklist_bypass";

pub async fn get_for_service(
    pool: &Pool,
    service_id: Uuid,
) -> Result<Option<ChecklistWithItems>, DbError> {
    let Some(checklist) =
        sqlx::query_as::<_, ServiceChecklist>(&format!("{SELECT_CHECKLIST} WHERE service_id = ?"))
            .bind(service_id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(None);
    };
    let items = sqlx::query_as::<_, ChecklistItem>(&format!(
        "{SELECT_ITEM} WHERE checklist_id = ? ORDER BY position, label"
    ))
    .bind(checklist.id)
    .fetch_all(pool)
    .await?;
    let bypasses = sqlx::query_as::<_, ChecklistBypass>(&format!(
        "{SELECT_BYPASS} WHERE checklist_id = ? ORDER BY created_at, label"
    ))
    .bind(checklist.id)
    .fetch_all(pool)
    .await?;
    Ok(Some(ChecklistWithItems {
        checklist,
        items,
        bypasses,
    }))
}

/// Creates an empty checklist (version 1) for a service that has none.
pub async fn create(
    pool: &Pool,
    service_id: Uuid,
    intro_text: Option<&str>,
) -> Result<ServiceChecklist, DbError> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO service_checklist (id, service_id, intro_text) VALUES (?, ?, ?)")
        .bind(id)
        .bind(service_id)
        .bind(intro_text)
        .execute(pool)
        .await?;
    sqlx::query_as::<_, ServiceChecklist>(&format!("{SELECT_CHECKLIST} WHERE id = ?"))
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(Into::into)
}

/// Replaces a service's checklist wholesale (creating it if needed), in one
/// transaction. An existing checklist keeps its id and has its version
/// bumped; its items and bypasses are replaced.
pub async fn replace(
    pool: &Pool,
    service_id: Uuid,
    replacement: &ReplaceChecklist,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;

    let existing: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM service_checklist WHERE service_id = ? FOR UPDATE")
            .bind(service_id)
            .fetch_optional(&mut *tx)
            .await?;
    let checklist_id = match existing {
        Some((id,)) => {
            sqlx::query(
                "UPDATE service_checklist SET intro_text = ?, active = ?, version = version + 1 \
                 WHERE id = ?",
            )
            .bind(&replacement.intro_text)
            .bind(replacement.active)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM service_checklist_item WHERE checklist_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM service_checklist_bypass WHERE checklist_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            id
        }
        None => {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO service_checklist (id, service_id, intro_text, active) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(id)
            .bind(service_id)
            .bind(&replacement.intro_text)
            .bind(replacement.active)
            .execute(&mut *tx)
            .await?;
            id
        }
    };

    for (position, item) in replacement.items.iter().enumerate() {
        sqlx::query(
            "INSERT INTO service_checklist_item \
             (id, checklist_id, position, label, help_text, required) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4())
        .bind(checklist_id)
        .bind(position as i32 + 1)
        .bind(&item.label)
        .bind(&item.help_text)
        .bind(item.required)
        .execute(&mut *tx)
        .await?;
    }
    for bypass in &replacement.bypasses {
        sqlx::query(
            "INSERT INTO service_checklist_bypass (id, checklist_id, label, reason_code) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4())
        .bind(checklist_id)
        .bind(&bypass.label)
        .bind(&bypass.reason_code)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Intro text and the active flag don't change which items an attestation
/// must cover, so unlike every item edit below this doesn't bump `version`.
pub async fn update_settings(
    pool: &Pool,
    checklist_id: Uuid,
    intro_text: Option<&str>,
    active: bool,
) -> Result<(), DbError> {
    sqlx::query("UPDATE service_checklist SET intro_text = ?, active = ? WHERE id = ?")
        .bind(intro_text)
        .bind(active)
        .bind(checklist_id)
        .execute(pool)
        .await?;
    Ok(())
}

async fn bump_version(tx: &mut Transaction<'_, MySql>, checklist_id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE service_checklist SET version = version + 1 WHERE id = ?")
        .bind(checklist_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn add_item(
    pool: &Pool,
    checklist_id: Uuid,
    label: &str,
    help_text: Option<&str>,
    required: bool,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO service_checklist_item \
         (id, checklist_id, position, label, help_text, required) \
         SELECT ?, ?, COALESCE(MAX(position), 0) + 1, ?, ?, ? \
         FROM service_checklist_item WHERE checklist_id = ?",
    )
    .bind(Uuid::new_v4())
    .bind(checklist_id)
    .bind(label)
    .bind(help_text)
    .bind(required)
    .bind(checklist_id)
    .execute(&mut *tx)
    .await?;
    bump_version(&mut tx, checklist_id).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_item(
    pool: &Pool,
    checklist_id: Uuid,
    item_id: Uuid,
    label: &str,
    help_text: Option<&str>,
    required: bool,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE service_checklist_item SET label = ?, help_text = ?, required = ? \
         WHERE id = ? AND checklist_id = ?",
    )
    .bind(label)
    .bind(help_text)
    .bind(required)
    .bind(item_id)
    .bind(checklist_id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() > 0 {
        bump_version(&mut tx, checklist_id).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn delete_item(pool: &Pool, checklist_id: Uuid, item_id: Uuid) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let result =
        sqlx::query("DELETE FROM service_checklist_item WHERE id = ? AND checklist_id = ?")
            .bind(item_id)
            .bind(checklist_id)
            .execute(&mut *tx)
            .await?;
    if result.rows_affected() > 0 {
        bump_version(&mut tx, checklist_id).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Swaps an item's position with its neighbor above (`up = true`) or below.
/// A no-op (and no version bump) at either end of the list.
pub async fn move_item(
    pool: &Pool,
    checklist_id: Uuid,
    item_id: Uuid,
    up: bool,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT id, position FROM service_checklist_item WHERE checklist_id = ? \
         ORDER BY position, label FOR UPDATE",
    )
    .bind(checklist_id)
    .fetch_all(&mut *tx)
    .await?;
    let Some(index) = rows.iter().position(|(id, _)| *id == item_id) else {
        return Ok(());
    };
    let neighbor = if up {
        index.checked_sub(1)
    } else {
        Some(index + 1).filter(|i| *i < rows.len())
    };
    if let Some(neighbor) = neighbor {
        // Renumber the whole list while swapping, which also repairs any
        // duplicate or gapped positions left by earlier deletes.
        let mut order: Vec<Uuid> = rows.iter().map(|(id, _)| *id).collect();
        order.swap(index, neighbor);
        for (position, id) in order.iter().enumerate() {
            sqlx::query("UPDATE service_checklist_item SET position = ? WHERE id = ?")
                .bind(position as i32 + 1)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        bump_version(&mut tx, checklist_id).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn add_bypass(
    pool: &Pool,
    checklist_id: Uuid,
    label: &str,
    reason_code: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO service_checklist_bypass (id, checklist_id, label, reason_code) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(checklist_id)
    .bind(label)
    .bind(reason_code)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_bypass(
    pool: &Pool,
    checklist_id: Uuid,
    bypass_id: Uuid,
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM service_checklist_bypass WHERE id = ? AND checklist_id = ?")
        .bind(bypass_id)
        .bind(checklist_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn record_event(
    pool: &Pool,
    service_id: Uuid,
    user_id: Uuid,
    checklist_version: i32,
    event: ChecklistEventKind,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO checklist_event (id, service_id, user_id, checklist_version, event) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(service_id)
    .bind(user_id)
    .bind(checklist_version)
    .bind(event)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn has_event(
    pool: &Pool,
    service_id: Uuid,
    user_id: Uuid,
    checklist_version: i32,
    event: ChecklistEventKind,
) -> Result<bool, DbError> {
    let row: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM checklist_event \
         WHERE service_id = ? AND user_id = ? AND checklist_version = ? AND event = ? LIMIT 1",
    )
    .bind(service_id)
    .bind(user_id)
    .bind(checklist_version)
    .bind(event)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// Distinct-user counts per event since `since`, plus how many viewers in
/// that window never submitted (via the checklist or a bypass) -- the raw
/// inputs to `ChecklistReport`.
pub struct EventCounts {
    pub viewers: i64,
    pub completions: i64,
    pub submissions: i64,
    pub bypasses: i64,
    pub deflected_viewers: i64,
}

pub async fn event_counts(
    pool: &Pool,
    service_id: Uuid,
    since: Timestamp,
) -> Result<EventCounts, DbError> {
    let (viewers, completions, submissions, bypasses): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT \
            COUNT(DISTINCT CASE WHEN event = 'viewed' THEN user_id END), \
            COUNT(DISTINCT CASE WHEN event = 'completed' THEN user_id END), \
            COUNT(DISTINCT CASE WHEN event IN ('submitted', 'bypassed') THEN user_id END), \
            COUNT(DISTINCT CASE WHEN event = 'bypassed' THEN user_id END) \
         FROM checklist_event WHERE service_id = ? AND created_at >= ?",
    )
    .bind(service_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    let (deflected_viewers,): (i64,) = sqlx::query_as(
        "SELECT COUNT(DISTINCT v.user_id) FROM checklist_event v \
         WHERE v.service_id = ? AND v.event = 'viewed' AND v.created_at >= ? \
           AND NOT EXISTS ( \
             SELECT 1 FROM checklist_event s \
             WHERE s.service_id = v.service_id AND s.user_id = v.user_id \
               AND s.event IN ('submitted', 'bypassed') AND s.created_at >= ?)",
    )
    .bind(service_id)
    .bind(since)
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok(EventCounts {
        viewers,
        completions,
        submissions,
        bypasses,
        deflected_viewers,
    })
}

/// A requester's saved checked-item ids for a checklist, with the version
/// they were saved against (the caller ignores a stale one).
pub async fn get_draft(
    pool: &Pool,
    user_id: Uuid,
    checklist_id: Uuid,
) -> Result<Option<(i32, Vec<Uuid>)>, DbError> {
    let row: Option<(i32, Json<Vec<Uuid>>)> = sqlx::query_as(
        "SELECT checklist_version, checked_item_ids_json FROM checklist_draft \
         WHERE user_id = ? AND checklist_id = ?",
    )
    .bind(user_id)
    .bind(checklist_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(version, ids)| (version, ids.0)))
}

pub async fn save_draft(
    pool: &Pool,
    user_id: Uuid,
    checklist_id: Uuid,
    checklist_version: i32,
    checked_item_ids: &[Uuid],
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO checklist_draft (user_id, checklist_id, checklist_version, checked_item_ids_json) \
         VALUES (?, ?, ?, ?) \
         ON DUPLICATE KEY UPDATE checklist_version = VALUES(checklist_version), \
            checked_item_ids_json = VALUES(checked_item_ids_json)",
    )
    .bind(user_id)
    .bind(checklist_id)
    .bind(checklist_version)
    .bind(Json(checked_item_ids))
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_draft(pool: &Pool, user_id: Uuid, checklist_id: Uuid) -> Result<(), DbError> {
    sqlx::query("DELETE FROM checklist_draft WHERE user_id = ? AND checklist_id = ?")
        .bind(user_id)
        .bind(checklist_id)
        .execute(pool)
        .await?;
    Ok(())
}
