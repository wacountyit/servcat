//! What people can do to a request once it's submitted, and finding
//! requests, shared by the JSON API and the web UI.

use serde::{Deserialize, Serialize};
use serde_json::json;
use servcat_db::{
    Pool,
    repositories::{
        approvals, instances,
        instances::Withdrawal,
        org_settings,
        request_events::{self, NewEvent},
        tickets,
    },
};
use servcat_model::{
    DispatchStatus, RequestEventKind, RequestFilter, RequestState, User, WorkflowInstance,
};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity, day_range},
    error::ApiError,
    state::AppState,
};

const MAX_MESSAGE_CHARS: usize = 5000;

/// The requester, staff, and anyone who is or was asked to approve it.
pub async fn can_view(
    pool: &Pool,
    user: &User,
    instance: &WorkflowInstance,
) -> Result<bool, ApiError> {
    Ok(instance.requester_user_id == user.id
        || user.is_staff()
        || approvals::is_involved_approver(pool, instance.id, user.id).await?)
}

pub async fn load(pool: &Pool, user: &User, id: Uuid) -> Result<WorkflowInstance, ApiError> {
    let instance = instances::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;
    if !can_view(pool, user, &instance).await? {
        return Err(ApiError::Forbidden);
    }
    Ok(instance)
}

fn message(text: &str) -> Result<&str, ApiError> {
    let text = text.trim();
    let problem = if text.is_empty() {
        "Write something first.".to_string()
    } else if text.chars().count() > MAX_MESSAGE_CHARS {
        format!("Keep it under {MAX_MESSAGE_CHARS} characters.")
    } else {
        return Ok(text);
    };
    Err(ApiError::Unprocessable {
        message: problem.clone(),
        field_errors: vec![servcat_workflow_engine::FieldError {
            field_key: "comment".into(),
            message: problem,
        }],
    })
}

/// Adds to a request's conversation. If an approver is waiting for the
/// requester, whatever the requester writes is the answer.
pub async fn comment(state: &AppState, user: &User, id: Uuid, text: &str) -> Result<(), ApiError> {
    let instance = load(&state.pool, user, id).await?;
    let text = message(text)?;
    if instance.submitted_at.is_none() {
        return Err(ApiError::Conflict(
            "this request hasn't been submitted yet".into(),
        ));
    }
    if instance.purged_at.is_some() {
        return Err(ApiError::Conflict(
            "this request is too old to comment on".into(),
        ));
    }
    let push = state.config.send_comments_to_tickets;
    let answered = instance.requester_user_id == user.id
        && instances::answer_info(&state.pool, id, user.id, text, push).await?;
    if !answered {
        let event = NewEvent {
            actor: Some(user.id),
            body: Some(text),
            email: true,
            push,
            ..NewEvent::new(RequestEventKind::Comment)
        };
        request_events::add(&state.pool, id, &event).await?;
    }
    state.dispatch_wake.notify_one();
    Ok(())
}

/// Asks the requester something on behalf of someone who may decide
/// `approval_id`, putting the approval on hold until they answer.
pub async fn request_info(
    state: &AppState,
    user: &User,
    approval_id: Uuid,
    question: &str,
) -> Result<WorkflowInstance, ApiError> {
    let approval = approvals::get_by_id(&state.pool, approval_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("approval not found".into()))?;
    let over = || ApiError::Conflict("this approval was already decided or has expired".into());
    if approval.status != servcat_model::ApprovalStatus::Pending {
        return Err(over());
    }
    if !approvals::can_decide(&state.pool, approval_id, user.id).await? {
        return Err(ApiError::Forbidden);
    }
    let question = message(question)?;
    let id = approval.workflow_instance_id;
    let push = state.config.send_comments_to_tickets;
    if !instances::request_info(&state.pool, id, user.id, question, push).await? {
        return Err(over());
    }
    audit_trail::record(
        &state.pool,
        Some(user.id),
        "approval.request_info",
        Entity::new(
            "workflow_instance",
            id,
            &servcat_approvals::item_name(&state.pool, id).await?,
        ),
        json!({ "approval_id": approval_id, "comment": question }),
    )
    .await?;
    instances::get_by_id(&state.pool, id)
        .await?
        .ok_or(ApiError::Internal)
}

/// Whether `user` may withdraw `instance`: its requester, or an admin.
pub fn may_withdraw(user: &User, instance: &WorkflowInstance) -> bool {
    instance.purged_at.is_none() && (instance.requester_user_id == user.id || user.is_admin())
}

/// Whether IT can be told about a withdrawal, through a comment on the
/// request's ticket.
pub async fn can_tell_it(state: &AppState, id: Uuid) -> Result<bool, ApiError> {
    let ticket = tickets::get_by_instance_id(&state.pool, id).await?;
    Ok(ticket
        .filter(|t| t.dispatch_status == DispatchStatus::Sent)
        .and_then(|t| state.connectors.for_ticket(&t).ok())
        .is_some_and(|c| c.accepts_comments()))
}

pub async fn withdraw(
    state: &AppState,
    user: &User,
    id: Uuid,
    reason: Option<&str>,
) -> Result<WorkflowInstance, ApiError> {
    let instance = load(&state.pool, user, id).await?;
    if !may_withdraw(user, &instance) {
        return Err(ApiError::Forbidden);
    }
    let reason = match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(reason) => Some(message(reason)?),
        None => None,
    };
    let can_tell_it = can_tell_it(state, id).await?;
    match instances::withdraw(&state.pool, id, user.id, reason, can_tell_it).await? {
        Withdrawal::Done => {}
        Withdrawal::MaybeWithIt => {
            return Err(ApiError::Conflict(
                "This request is on its way to IT and may already be there, so it can't be \
                 withdrawn right now. Try again once its ticket shows up here."
                    .into(),
            ));
        }
        Withdrawal::WithIt => {
            let contact = org_settings::get(&state.pool).await?.support_contact;
            return Err(ApiError::Conflict(format!(
                "IT already has this request, and ServCat can't tell them it's withdrawn. \
                 Please contact {}.",
                contact.as_deref().unwrap_or("IT support")
            )));
        }
        Withdrawal::AlreadyOver => {
            return Err(ApiError::Conflict("this request has already ended".into()));
        }
    }
    state.dispatch_wake.notify_one();
    audit_trail::record(
        &state.pool,
        Some(user.id),
        "request.withdraw",
        Entity::new(
            "workflow_instance",
            id,
            &servcat_approvals::item_name(&state.pool, id).await?,
        ),
        json!({ "was": instance.status, "reason": reason }),
    )
    .await?;
    instances::get_by_id(&state.pool, id)
        .await?
        .ok_or(ApiError::Internal)
}

/// Filters for a list of requests as they arrive in a query string. Blank
/// means unset, since that's what an untouched form field submits.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestQuery {
    pub q: String,
    /// `open`, `finished`, `needs_reply`, or a request's status.
    pub state: String,
    pub item: String,
    pub department: String,
    /// `YYYY-MM-DD`, both inclusive, in the organization's timezone.
    pub from: String,
    pub to: String,
    /// Days without anything happening.
    pub stuck: String,
}

impl RequestQuery {
    pub fn filter(&self, tz: &str) -> Result<RequestFilter, ApiError> {
        let text = |value: &str| Some(value.trim().to_string()).filter(|v| !v.is_empty());
        let id = |value: &str| {
            text(value)
                .map(|v| {
                    v.parse::<Uuid>()
                        .map_err(|_| ApiError::BadRequest(format!("'{v}' is not an id")))
                })
                .transpose()
        };
        let state = text(&self.state)
            .map(|v| match v.as_str() {
                "open" => Ok(RequestState::Open),
                "finished" => Ok(RequestState::Finished),
                "needs_reply" => Ok(RequestState::NeedsReply),
                status => status
                    .parse()
                    .map(RequestState::Status)
                    .map_err(|_| ApiError::BadRequest(format!("'{v}' is not a request state"))),
            })
            .transpose()?;
        let stuck_days = text(&self.stuck)
            .map(|v| {
                v.parse::<i64>()
                    .ok()
                    .filter(|days| (1..=3650).contains(days))
                    .ok_or_else(|| ApiError::BadRequest(format!("'{v}' is not a number of days")))
            })
            .transpose()?;
        let (from, before) = day_range(&self.from, &self.to, tz)?;
        Ok(RequestFilter {
            requester: None,
            state,
            submitted_only: false,
            catalog_item: id(&self.item)?,
            department: id(&self.department)?,
            from,
            before,
            stuck_days,
            text: text(&self.q),
        })
    }

    /// The same, for staff: requests nobody has submitted yet are left out
    /// unless asked for.
    pub fn staff_filter(&self, tz: &str) -> Result<RequestFilter, ApiError> {
        let mut filter = self.filter(tz)?;
        filter.submitted_only = filter.state
            != Some(RequestState::Status(
                servcat_model::InstanceStatus::InProgress,
            ));
        Ok(filter)
    }

    /// Back to a query string, leaving out blanks.
    pub fn encode(&self) -> String {
        let mut out = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in [
            ("q", &self.q),
            ("state", &self.state),
            ("item", &self.item),
            ("department", &self.department),
            ("from", &self.from),
            ("to", &self.to),
            ("stuck", &self.stuck),
        ] {
            if !value.trim().is_empty() {
                out.append_pair(key, value.trim());
            }
        }
        out.finish()
    }
}
