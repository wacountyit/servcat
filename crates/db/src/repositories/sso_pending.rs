//! Entra ID sign-ins under way. Each row can be taken once, before it
//! expires. Callers pass a hash of the secret the browser holds.

use uuid::Uuid;

use crate::{DbError, Pool};

pub async fn add_login(
    pool: &Pool,
    id: &[u8],
    pkce_verifier: &str,
    nonce: &str,
    ttl_seconds: i64,
) -> Result<(), DbError> {
    purge(pool).await?;
    sqlx::query(
        "INSERT INTO sso_pending (id, kind, pkce_verifier, nonce, expires_at) \
         VALUES (?, 'login', ?, ?, DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND))",
    )
    .bind(id)
    .bind(pkce_verifier)
    .bind(nonce)
    .bind(ttl_seconds)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn add_handoff(
    pool: &Pool,
    id: &[u8],
    user_id: Uuid,
    ttl_seconds: i64,
) -> Result<(), DbError> {
    purge(pool).await?;
    sqlx::query(
        "INSERT INTO sso_pending (id, kind, user_id, expires_at) \
         VALUES (?, 'handoff', ?, DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND))",
    )
    .bind(id)
    .bind(user_id)
    .bind(ttl_seconds)
    .execute(pool)
    .await?;
    Ok(())
}

/// The PKCE verifier and nonce.
pub async fn take_login(pool: &Pool, id: &[u8]) -> Result<Option<(String, String)>, DbError> {
    let found = sqlx::query_as(
        "SELECT pkce_verifier, nonce FROM sso_pending \
         WHERE id = ? AND kind = 'login' AND expires_at > CURRENT_TIMESTAMP",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(if found.is_some() && remove(pool, id).await? {
        found
    } else {
        None
    })
}

/// Who signed in.
pub async fn take_handoff(pool: &Pool, id: &[u8]) -> Result<Option<Uuid>, DbError> {
    let found = sqlx::query_scalar(
        "SELECT user_id FROM sso_pending \
         WHERE id = ? AND kind = 'handoff' AND expires_at > CURRENT_TIMESTAMP",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(if found.is_some() && remove(pool, id).await? {
        found
    } else {
        None
    })
}

/// `false` if someone else took it first.
async fn remove(pool: &Pool, id: &[u8]) -> Result<bool, DbError> {
    let result = sqlx::query("DELETE FROM sso_pending WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

async fn purge(pool: &Pool) -> Result<(), DbError> {
    sqlx::query("DELETE FROM sso_pending WHERE expires_at <= CURRENT_TIMESTAMP")
        .execute(pool)
        .await?;
    Ok(())
}
