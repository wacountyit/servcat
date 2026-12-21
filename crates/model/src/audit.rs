use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{Id, Timestamp};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct AuditLogEntry {
    pub id: Id,
    pub actor_user_id: Option<Id>,
    pub action: String,
    pub entity_type: String,
    pub entity_id: Option<String>,
    pub metadata_json: Option<JsonValue>,
    pub created_at: Timestamp,
    /// Position in the log, and the keyed hash that protects it. `None` for
    /// an entry ServCat didn't write.
    pub seq: Option<i64>,
    pub hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewAuditLogEntry {
    pub actor_user_id: Option<Id>,
    pub action: String,
    pub entity_type: String,
    pub entity_id: Option<String>,
    pub metadata_json: Option<JsonValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditActor {
    User(Id),
    /// Nobody signed in: background work, and failed sign-ins.
    System,
}

/// Which audit entries to read; `None` everywhere means all of them.
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    pub actor: Option<AuditActor>,
    /// An exact action, or everything under a prefix: `approval.*`.
    pub action: Option<String>,
    pub entity_type: Option<String>,
    pub entity_id: Option<String>,
    /// At or after.
    pub from: Option<Timestamp>,
    /// Strictly before.
    pub before: Option<Timestamp>,
}
