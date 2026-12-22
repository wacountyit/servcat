//! Writing audit entries, and the filters for reading them back, shared by
//! the JSON API and the web UI.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue, json};
use servcat_db::{Pool, repositories::audit};
use servcat_model::{AuditActor, AuditFilter, NewAuditLogEntry, Timestamp};
use uuid::Uuid;

use crate::{client_info::ClientInfo, error::ApiError, timezone};

/// What an entry is about. `name` is stored with it, so the entry still
/// reads sensibly after a rename or deletion.
#[derive(Debug, Clone, Copy)]
pub struct Entity<'a> {
    pub kind: &'static str,
    pub id: Option<Uuid>,
    pub name: &'a str,
}

impl<'a> Entity<'a> {
    pub fn new(kind: &'static str, id: Uuid, name: &'a str) -> Self {
        Entity {
            kind,
            id: Some(id),
            name,
        }
    }
}

/// `metadata` must be a JSON object; the entity's name is added to it.
pub async fn record(
    pool: &Pool,
    actor: Option<Uuid>,
    action: &str,
    entity: Entity<'_>,
    mut metadata: JsonValue,
) -> Result<(), ApiError> {
    metadata["name"] = json!(entity.name);
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: actor,
            action: action.into(),
            entity_type: entity.kind.into(),
            entity_id: entity.id.map(|id| id.to_string()),
            metadata_json: Some(metadata),
        },
    )
    .await?;
    Ok(())
}

/// Records which fields differ between `before` and `after`, as
/// `{"changes": {"<field>": {"from": ..., "to": ...}}}`. Saving a form
/// without changing anything records nothing.
pub async fn record_change<T: Serialize>(
    pool: &Pool,
    actor: impl Into<Option<Uuid>>,
    action: &str,
    entity: Entity<'_>,
    before: &T,
    after: &T,
) -> Result<(), ApiError> {
    let changes = changes(before, after);
    if changes.is_empty() {
        return Ok(());
    }
    let metadata = json!({ "changes": changes });
    record(pool, actor.into(), action, entity, metadata).await
}

fn changes<T: Serialize>(before: &T, after: &T) -> Map<String, JsonValue> {
    let object = |value: &T| match serde_json::to_value(value) {
        Ok(JsonValue::Object(map)) => map,
        _ => Map::new(),
    };
    let mut before = object(before);
    object(after)
        .into_iter()
        .filter(|(field, _)| field != "updated_at")
        .filter_map(|(field, to)| {
            let from = before.remove(&field).unwrap_or(JsonValue::Null);
            (from != to).then(|| (field, json!({ "from": from, "to": to })))
        })
        .collect()
}

pub async fn record_login(
    pool: &Pool,
    user: &servcat_model::User,
    method: &str,
    client: &ClientInfo,
) -> Result<(), ApiError> {
    record(
        pool,
        Some(user.id),
        "auth.login",
        Entity::new("user", user.id, &user.display_name),
        json!({ "method": method, "client": client }),
    )
    .await
}

/// `user` is the account that was tried, if there is one.
pub async fn record_failed_login(
    pool: &Pool,
    user: Option<&servcat_model::User>,
    email: &str,
    reason: &str,
    client: &ClientInfo,
) -> Result<(), ApiError> {
    // People do type their password into the wrong box; don't keep it.
    let email: String = if user.is_some() || email.contains('@') {
        email.chars().take(255).collect()
    } else {
        "(not an email address)".into()
    };
    record(
        pool,
        None,
        "auth.login.failed",
        Entity {
            kind: "user",
            id: user.map(|u| u.id),
            name: user.map_or("(no such account)", |u| &u.display_name),
        },
        json!({ "email": email, "reason": reason, "client": client }),
    )
    .await
}

/// When the days `from` to `to` (each `YYYY-MM-DD` or blank, both included)
/// begin and end in `tz`.
pub fn day_range(
    from: &str,
    to: &str,
    tz: &str,
) -> Result<(Option<Timestamp>, Option<Timestamp>), ApiError> {
    let date = |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            return Ok(None);
        }
        value.parse::<NaiveDate>().map(Some).map_err(|_| {
            ApiError::BadRequest(format!("'{value}' is not a date (expected YYYY-MM-DD)"))
        })
    };
    Ok((
        date(from)?.map(|d| timezone::start_of_day(d, tz)),
        date(to)?
            .and_then(|d| d.succ_opt())
            .map(|d| timezone::start_of_day(d, tz)),
    ))
}

/// The filters as they arrive in a query string. Blank means unset, since
/// that's what an untouched form field submits.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditQuery {
    /// A user id, or `system`.
    pub actor: String,
    /// An action, or a group of them: `approval.*`.
    pub action: String,
    pub entity_type: String,
    pub entity_id: String,
    /// `YYYY-MM-DD`, both inclusive, in the organization's timezone.
    pub from: String,
    pub to: String,
}

impl AuditQuery {
    pub fn filter(&self, tz: &str) -> Result<AuditFilter, ApiError> {
        let text = |value: &str| Some(value.trim().to_string()).filter(|v| !v.is_empty());
        let (from, before) = day_range(&self.from, &self.to, tz)?;
        Ok(AuditFilter {
            actor: text(&self.actor)
                .map(|v| match v.as_str() {
                    "system" => Ok(AuditActor::System),
                    id => id
                        .parse()
                        .map(AuditActor::User)
                        .map_err(|_| ApiError::BadRequest(format!("'{id}' is not a user id"))),
                })
                .transpose()?,
            action: text(&self.action),
            entity_type: text(&self.entity_type),
            entity_id: text(&self.entity_id),
            from,
            before,
        })
    }

    /// Back to a query string, leaving out blanks.
    pub fn encode(&self) -> String {
        let mut out = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in [
            ("actor", &self.actor),
            ("action", &self.action),
            ("entity_type", &self.entity_type),
            ("entity_id", &self.entity_id),
            ("from", &self.from),
            ("to", &self.to),
        ] {
            if !value.trim().is_empty() {
                out.append_pair(key, value.trim());
            }
        }
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_fields_are_kept() {
        let before = json!({ "name": "A", "size": 1, "gone": true, "updated_at": 1 });
        let after = json!({ "name": "B", "size": 1, "gone": null, "updated_at": 2 });
        assert_eq!(
            JsonValue::Object(changes(&before, &after)),
            json!({
                "name": { "from": "A", "to": "B" },
                "gone": { "from": true, "to": null },
            })
        );
    }

    #[test]
    fn dates_cover_whole_local_days() {
        let query = AuditQuery {
            from: "2026-03-08".into(),
            to: "2026-03-08".into(),
            ..Default::default()
        };
        // The day US clocks go forward is 23 hours long.
        let filter = query.filter("America/Chicago").unwrap();
        assert_eq!(
            filter.from.unwrap().to_rfc3339(),
            "2026-03-08T06:00:00+00:00"
        );
        assert_eq!(
            filter.before.unwrap().to_rfc3339(),
            "2026-03-09T05:00:00+00:00"
        );
        assert!(filter.actor.is_none() && filter.action.is_none());

        for bad in ["yesterday", "2026-13-01"] {
            let query = AuditQuery {
                from: bad.into(),
                ..Default::default()
            };
            assert!(query.filter("UTC").is_err(), "{bad}");
        }
    }
}
