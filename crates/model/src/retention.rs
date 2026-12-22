use serde::{Deserialize, Serialize};

use crate::{Id, ServiceKind, Timestamp};

/// Months to keep what's in a request once it has ended; `None` is forever.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionRules {
    pub request: Option<i32>,
    pub troubleshooting: Option<i32>,
    pub urgent: Option<i32>,
    /// Requests started and never submitted, since they were last touched.
    pub unsubmitted: Option<i32>,
}

/// What a rule covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetentionClass {
    Finished(ServiceKind),
    Unsubmitted,
}

impl RetentionClass {
    pub const ALL: [RetentionClass; 4] = [
        RetentionClass::Finished(ServiceKind::Request),
        RetentionClass::Finished(ServiceKind::Troubleshooting),
        RetentionClass::Finished(ServiceKind::Urgent),
        RetentionClass::Unsubmitted,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            RetentionClass::Finished(kind) => kind.as_str(),
            RetentionClass::Unsubmitted => "unsubmitted",
        }
    }
}

impl RetentionRules {
    pub fn get(&self, class: RetentionClass) -> Option<i32> {
        match class {
            RetentionClass::Finished(ServiceKind::Request) => self.request,
            RetentionClass::Finished(ServiceKind::Troubleshooting) => self.troubleshooting,
            RetentionClass::Finished(ServiceKind::Urgent) => self.urgent,
            RetentionClass::Unsubmitted => self.unsubmitted,
        }
    }

    pub fn set(&mut self, class: RetentionClass, months: Option<i32>) {
        *match class {
            RetentionClass::Finished(ServiceKind::Request) => &mut self.request,
            RetentionClass::Finished(ServiceKind::Troubleshooting) => &mut self.troubleshooting,
            RetentionClass::Finished(ServiceKind::Urgent) => &mut self.urgent,
            RetentionClass::Unsubmitted => &mut self.unsubmitted,
        } = months;
    }
}

/// A request that's kept whatever the rules say.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct HeldRequest {
    pub id: Id,
    pub item_name: String,
    pub requester_name: String,
    pub hold_reason: String,
    pub created_at: Timestamp,
}
