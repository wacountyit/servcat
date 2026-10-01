//! Per-service approval chains: an ordered list of approval steps that must
//! all pass before a request's ticket is dispatched. `ServiceApprovalStep`
//! is what an admin configures; `InstanceApprovalStep` is a request's own
//! copy, taken when its chain starts. Resolution (who approves each step)
//! lives in the approvals crate; driving the chain lives in the server's
//! orchestrator.

use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStepType {
    /// The requester's manager.
    Manager,
    /// The head of the requester's department (or its active delegate).
    DepartmentHead,
    /// Members of the `finance` approver group.
    Finance,
    /// Members of the `security` approver group.
    Security,
    /// Members of the `data_owner` approver group.
    DataOwner,
    /// Members of the approver group named by the step's `group_name`.
    Group,
}

sql_string_enum!(ApprovalStepType {
    Manager => "manager",
    DepartmentHead => "department_head",
    Finance => "finance",
    Security => "security",
    DataOwner => "data_owner",
    Group => "group",
});

impl ApprovalStepType {
    pub const ALL: [ApprovalStepType; 6] = [
        ApprovalStepType::Manager,
        ApprovalStepType::DepartmentHead,
        ApprovalStepType::Finance,
        ApprovalStepType::Security,
        ApprovalStepType::DataOwner,
        ApprovalStepType::Group,
    ];

    /// The approver group a group-backed step type routes to.
    pub fn default_group(&self) -> Option<&'static str> {
        match self {
            ApprovalStepType::Finance => Some("finance"),
            ApprovalStepType::Security => Some("security"),
            ApprovalStepType::DataOwner => Some("data_owner"),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ApprovalStepType::Manager => "Manager",
            ApprovalStepType::DepartmentHead => "Department head",
            ApprovalStepType::Finance => "Finance",
            ApprovalStepType::Security => "Security",
            ApprovalStepType::DataOwner => "Data owner",
            ApprovalStepType::Group => "Group",
        }
    }
}

/// One configured step: `manager`, `department_head`, `finance`,
/// `security`, `data_owner`, or `group:<name>` (written and parsed in that
/// compact form by `ApprovalStepSpec::parse`/`Display`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalStepSpec {
    pub step_type: ApprovalStepType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
}

impl ApprovalStepSpec {
    pub fn new(step_type: ApprovalStepType) -> Self {
        Self {
            step_type,
            group_name: None,
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if let Some(name) = s.strip_prefix("group:") {
            let name = name.trim();
            if name.is_empty() {
                return Err("a group step needs a group name, e.g. group:facilities".into());
            }
            return Ok(Self {
                step_type: ApprovalStepType::Group,
                group_name: Some(name.to_string()),
            });
        }
        let step_type: ApprovalStepType = s.parse()?;
        if step_type == ApprovalStepType::Group {
            return Err("write a group step as group:<name>".into());
        }
        Ok(Self::new(step_type))
    }

    /// The approver group this step routes to, if it's group-backed.
    pub fn group(&self) -> Option<&str> {
        self.step_type
            .default_group()
            .or(self.group_name.as_deref())
    }

    pub fn label(&self) -> String {
        match (&self.step_type, &self.group_name) {
            (ApprovalStepType::Group, Some(name)) => format!("{name} group"),
            (step_type, _) => step_type.label().to_string(),
        }
    }
}

impl std::fmt::Display for ApprovalStepSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.step_type, &self.group_name) {
            (ApprovalStepType::Group, Some(name)) => write!(f, "group:{name}"),
            (step_type, _) => f.write_str(step_type.as_str()),
        }
    }
}

/// The catalog's human-readable approval label for a chain ("Manager and
/// department head approval"), generated from the steps so it can't drift
/// from what actually happens.
pub fn chain_label(steps: &[ApprovalStepSpec]) -> String {
    let labels: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let label = s.label();
            if i == 0 { label } else { label.to_lowercase() }
        })
        .collect();
    match labels.as_slice() {
        [] => "None".to_string(),
        [one] => format!("{one} approval"),
        [rest @ .., last] => format!("{}, then {last} approval", rest.join(", then ")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ServiceApprovalStep {
    pub id: Id,
    pub service_id: Id,
    pub position: i32,
    pub step_type: ApprovalStepType,
    pub group_name: Option<String>,
}

impl ServiceApprovalStep {
    pub fn spec(&self) -> ApprovalStepSpec {
        ApprovalStepSpec {
            step_type: self.step_type,
            group_name: self.group_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainStepStatus {
    /// Not reached yet.
    Waiting,
    /// Active: its approvers have pending approvals.
    Pending,
    Approved,
    Rejected,
    /// Never needed (e.g. the same person already approved an earlier step).
    Skipped,
}

sql_string_enum!(ChainStepStatus {
    Waiting => "waiting",
    Pending => "pending",
    Approved => "approved",
    Rejected => "rejected",
    Skipped => "skipped",
});

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct InstanceApprovalStep {
    pub id: Id,
    pub workflow_instance_id: Id,
    pub position: i32,
    pub step_type: ApprovalStepType,
    pub group_name: Option<String>,
    pub label: String,
    pub status: ChainStepStatus,
    pub routed_via: Option<String>,
    pub routing_note: Option<String>,
    pub department_id: Option<Id>,
    pub planned_approver_ids: Option<sqlx::types::Json<Vec<Id>>>,
    pub decided_by: Option<Id>,
    pub decided_at: Option<Timestamp>,
    pub comment: Option<String>,
    pub activated_at: Option<Timestamp>,
    pub reminded_at: Option<Timestamp>,
    pub escalated_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl InstanceApprovalStep {
    pub fn spec(&self) -> ApprovalStepSpec {
        ApprovalStepSpec {
            step_type: self.step_type,
            group_name: self.group_name.clone(),
        }
    }

    /// `pending_approvals.step_id` for this step's approvals.
    pub fn approval_step_id(&self) -> String {
        chain_approval_step_id(self.position)
    }
}

pub const CHAIN_STEP_PREFIX: &str = "chain:";

pub fn chain_approval_step_id(position: i32) -> String {
    format!("{CHAIN_STEP_PREFIX}{position}")
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ApproverGroup {
    pub id: Id,
    pub name: String,
    pub description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_parse_and_print_in_the_compact_form() {
        for s in ["manager", "department_head", "finance", "group:facilities"] {
            assert_eq!(ApprovalStepSpec::parse(s).unwrap().to_string(), s);
        }
        assert!(ApprovalStepSpec::parse("group:").is_err());
        assert!(ApprovalStepSpec::parse("group").is_err());
        assert!(ApprovalStepSpec::parse("ceo").is_err());
        assert_eq!(
            ApprovalStepSpec::parse("finance").unwrap().group(),
            Some("finance")
        );
        assert_eq!(
            ApprovalStepSpec::parse("group:fac").unwrap().group(),
            Some("fac")
        );
        assert_eq!(ApprovalStepSpec::parse("manager").unwrap().group(), None);
    }

    #[test]
    fn labels_are_generated_from_the_steps() {
        let chain = |specs: &[&str]| {
            chain_label(
                &specs
                    .iter()
                    .map(|s| ApprovalStepSpec::parse(s).unwrap())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(chain(&[]), "None");
        assert_eq!(chain(&["manager"]), "Manager approval");
        assert_eq!(
            chain(&["manager", "department_head", "finance"]),
            "Manager, then department head, then finance approval"
        );
        assert_eq!(chain(&["group:facilities"]), "facilities group approval");
    }
}
