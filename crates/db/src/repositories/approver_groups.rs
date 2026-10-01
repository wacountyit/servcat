use servcat_model::{ApproverGroup, User};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, name, description FROM approver_groups";

pub async fn list(pool: &Pool) -> Result<Vec<ApproverGroup>, DbError> {
    let groups = sqlx::query_as::<_, ApproverGroup>(&format!("{SELECT} ORDER BY name"))
        .fetch_all(pool)
        .await?;
    Ok(groups)
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<ApproverGroup>, DbError> {
    let group = sqlx::query_as::<_, ApproverGroup>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(group)
}

pub async fn get_by_name(pool: &Pool, name: &str) -> Result<Option<ApproverGroup>, DbError> {
    let group = sqlx::query_as::<_, ApproverGroup>(&format!("{SELECT} WHERE name = ?"))
        .bind(name)
        .fetch_optional(pool)
        .await?;
    Ok(group)
}

/// Creates the group if no group has that name yet; returns it either way.
pub async fn ensure(
    pool: &Pool,
    name: &str,
    description: Option<&str>,
) -> Result<ApproverGroup, DbError> {
    sqlx::query("INSERT IGNORE INTO approver_groups (id, name, description) VALUES (?, ?, ?)")
        .bind(Uuid::new_v4())
        .bind(name)
        .bind(description)
        .execute(pool)
        .await?;
    get_by_name(pool, name)
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "approver_group",
            id: name.to_string(),
        })
}

pub async fn delete(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("DELETE FROM approver_groups WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The group's members (active or not), by display name.
pub async fn members(pool: &Pool, group_id: Uuid) -> Result<Vec<Uuid>, DbError> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT m.user_id FROM approver_group_members m JOIN users u ON u.id = m.user_id \
         WHERE m.group_id = ? ORDER BY u.display_name",
    )
    .bind(group_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Active members only -- the people a group approval actually goes to.
pub async fn active_members(pool: &Pool, group_id: Uuid) -> Result<Vec<User>, DbError> {
    let mut out = Vec::new();
    for id in members(pool, group_id).await? {
        if let Some(user) = super::users::get_by_id(pool, id).await?
            && user.is_active
        {
            out.push(user);
        }
    }
    Ok(out)
}

pub async fn add_member(pool: &Pool, group_id: Uuid, user_id: Uuid) -> Result<(), DbError> {
    sqlx::query("INSERT IGNORE INTO approver_group_members (group_id, user_id) VALUES (?, ?)")
        .bind(group_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn remove_member(pool: &Pool, group_id: Uuid, user_id: Uuid) -> Result<(), DbError> {
    sqlx::query("DELETE FROM approver_group_members WHERE group_id = ? AND user_id = ?")
        .bind(group_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}
