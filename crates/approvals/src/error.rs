use servcat_model::Role;

/// Why an approval step couldn't be routed to anyone. Each one is a
/// specific, fixable setup problem (listed for admins at `/admin/routing`);
/// when the org has a fallback approver group, the step goes there instead
/// and this becomes the routing note on the step.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoutingProblem {
    #[error("Requester has no manager assigned")]
    RequesterHasNoManager,

    #[error("Requester is listed as their own manager")]
    ManagerIsRequester,

    #[error("Requester's manager ({0}) is deactivated")]
    ManagerInactive(String),

    #[error("Requester has no department assigned")]
    RequesterHasNoDepartment,

    #[error("Department \"{0}\" has no department head assigned")]
    DepartmentHasNoHead(String),

    #[error("Department \"{department}\"'s head ({head}) is deactivated")]
    DepartmentHeadInactive { department: String, head: String },

    #[error(
        "Requester is the head of department \"{0}\", and there's no parent department head to \
         escalate to"
    )]
    RequesterIsDepartmentHead(String),

    #[error("No active user other than the requester holds role '{}' in the requester's department", .0.as_str())]
    NoUserWithRoleInDepartment(Role),

    #[error("The approver this step names is missing or deactivated")]
    StaticApproverUnavailable,

    #[error("The approver this step names is the requester")]
    ApproverIsRequester,

    #[error("Approver group \"{0}\" doesn't exist")]
    GroupMissing(String),

    #[error("Approver group \"{0}\" has no active members other than the requester")]
    GroupHasNoEligibleMembers(String),
}

impl RoutingProblem {
    /// Stable machine-readable code for the JSON API and logs.
    pub fn code(&self) -> &'static str {
        match self {
            RoutingProblem::RequesterHasNoManager => "requester_has_no_manager",
            RoutingProblem::ManagerIsRequester => "manager_is_requester",
            RoutingProblem::ManagerInactive(_) => "manager_inactive",
            RoutingProblem::RequesterHasNoDepartment => "requester_has_no_department",
            RoutingProblem::DepartmentHasNoHead(_) => "department_has_no_head",
            RoutingProblem::DepartmentHeadInactive { .. } => "department_head_inactive",
            RoutingProblem::RequesterIsDepartmentHead(_) => "requester_is_department_head",
            RoutingProblem::NoUserWithRoleInDepartment(_) => "no_user_with_role_in_department",
            RoutingProblem::StaticApproverUnavailable => "static_approver_unavailable",
            RoutingProblem::ApproverIsRequester => "approver_is_requester",
            RoutingProblem::GroupMissing(_) => "approver_group_missing",
            RoutingProblem::GroupHasNoEligibleMembers(_) => "approver_group_empty",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApprovalsError {
    #[error("database error: {0}")]
    Db(#[from] servcat_db::DbError),

    #[error("cannot resolve an approver: {0}")]
    Routing(RoutingProblem),

    #[error("approval {0} was already decided or has expired")]
    AlreadyDecided(uuid::Uuid),

    #[error("user {user_id} is not the approver for approval {approval_id}")]
    NotTheApprover {
        approval_id: uuid::Uuid,
        user_id: uuid::Uuid,
    },

    #[error("nobody can approve their own request")]
    SelfApproval,

    #[error("a rejection needs a reason")]
    RejectionNeedsReason,

    #[error("approval {0} not found")]
    NotFound(uuid::Uuid),
}
