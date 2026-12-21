use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestEventKind {
    Submitted,
    /// One step of an approval chain passed.
    StepApproved,
    /// Nothing is left to approve.
    Approved,
    Rejected,
    TicketCreated,
    TicketFailed,
    /// IT moved the ticket to another status, short of finishing it.
    ItStatus,
    Resolved,
    Closed,
    Reopened,
    Cancelled,
    /// An approver asked the requester something.
    InfoRequested,
    InfoProvided,
    Comment,
}

sql_string_enum!(RequestEventKind {
    Submitted => "submitted",
    StepApproved => "step_approved",
    Approved => "approved",
    Rejected => "rejected",
    TicketCreated => "ticket_created",
    TicketFailed => "ticket_failed",
    ItStatus => "it_status",
    Resolved => "resolved",
    Closed => "closed",
    Reopened => "reopened",
    Cancelled => "cancelled",
    InfoRequested => "info_requested",
    InfoProvided => "info_provided",
    Comment => "comment",
});

impl RequestEventKind {
    /// Part of the conversation, rather than something that happened.
    pub fn is_message(&self) -> bool {
        matches!(
            self,
            RequestEventKind::Comment
                | RequestEventKind::InfoRequested
                | RequestEventKind::InfoProvided
        )
    }
}

/// An entry on a request's timeline.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RequestEvent {
    pub id: i64,
    pub workflow_instance_id: Id,
    pub kind: RequestEventKind,
    /// `None` for the ticketing system, or ServCat itself.
    pub actor_user_id: Option<Id>,
    pub detail: Option<String>,
    /// Something a person wrote.
    pub body: Option<String>,
    pub created_at: Timestamp,
    /// `pending`, `sent` or `failed` if this is to be added to the ticket.
    pub push_status: Option<String>,
    #[serde(skip)]
    pub push_attempts: i32,
    #[serde(skip)]
    pub push_error: Option<String>,
}

/// Emails a person can turn off. The rest always go out: a rejection, a
/// question that's holding up their request, an approval waiting on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Submitted,
    Approved,
    TicketCreated,
    Resolved,
    Comment,
}

sql_string_enum!(NotificationKind {
    Submitted => "submitted",
    Approved => "approved",
    TicketCreated => "ticket_created",
    Resolved => "resolved",
    Comment => "comment",
});

impl NotificationKind {
    pub const ALL: [NotificationKind; 5] = [
        NotificationKind::Submitted,
        NotificationKind::Approved,
        NotificationKind::TicketCreated,
        NotificationKind::Resolved,
        NotificationKind::Comment,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            NotificationKind::Submitted => "I submit a request",
            NotificationKind::Approved => "My request is approved",
            NotificationKind::TicketCreated => "IT gets my request, with the ticket link",
            NotificationKind::Resolved => "IT resolves or closes my request",
            NotificationKind::Comment => "Someone comments on a request I'm part of",
        }
    }
}
