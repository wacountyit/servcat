//! Locks shared by every copy of the server that uses the same database.

use std::future::Future;

use sqlx::Connection;

use crate::{DbError, Pool};

/// Runs `work` while holding the lock called `name`, waiting up to
/// `wait_seconds` for it. `None` if someone else kept it that long.
///
/// The lock belongs to a connection of its own, so the database lets go of
/// it if this process dies.
pub async fn with<T>(
    pool: &Pool,
    name: &str,
    wait_seconds: u32,
    work: impl Future<Output = T>,
) -> Result<Option<T>, DbError> {
    // Not one of the pool's: that would be handed back still locked if
    // `work` were cancelled.
    let mut conn = pool.acquire().await?.detach();
    // Lock names are shared by all of a server's databases.
    let taken: Option<i64> =
        sqlx::query_scalar("SELECT GET_LOCK(LEFT(CONCAT(DATABASE(), '.', ?), 64), ?)")
            .bind(name)
            .bind(wait_seconds)
            .fetch_one(&mut conn)
            .await?;
    let result = match taken {
        Some(1) => {
            let result = work.await;
            // Closing would do, but not necessarily before the next attempt.
            let _ = sqlx::query("DO RELEASE_LOCK(LEFT(CONCAT(DATABASE(), '.', ?), 64))")
                .bind(name)
                .execute(&mut conn)
                .await;
            Some(result)
        }
        _ => None,
    };
    let _ = conn.close().await;
    Ok(result)
}
