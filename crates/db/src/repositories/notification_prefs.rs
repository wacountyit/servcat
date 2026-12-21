use servcat_model::NotificationKind;
use uuid::Uuid;

use crate::{DbError, Pool};

/// The emails `user_id` has turned off.
pub async fn opted_out(pool: &Pool, user_id: Uuid) -> Result<Vec<NotificationKind>, DbError> {
    let kinds = sqlx::query_scalar("SELECT kind FROM notification_opt_outs WHERE user_id = ?")
        .bind(user_id)
        .fetch_all(pool)
        .await?;
    Ok(kinds)
}

pub async fn set_opted_out(
    pool: &Pool,
    user_id: Uuid,
    kinds: &[NotificationKind],
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM notification_opt_outs WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    for kind in kinds {
        sqlx::query("INSERT INTO notification_opt_outs (user_id, kind) VALUES (?, ?)")
            .bind(user_id)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
