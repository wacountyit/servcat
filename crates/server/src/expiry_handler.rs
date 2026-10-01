use async_trait::async_trait;
use servcat_approvals::ExpiredApprovalHandler;
use servcat_model::PendingApproval;

use crate::{orchestrator, state::AppState};

/// Bridges the approvals crate's timeout poller back into the orchestrator:
/// an expired `WaitForApproval` step is treated as a rejection, resuming the
/// instance down its `on_reject` path.
pub struct ServerExpiryHandler(pub AppState);

#[async_trait]
impl ExpiredApprovalHandler for ServerExpiryHandler {
    async fn handle_expired(&self, approval: PendingApproval) {
        let deps = orchestrator::Deps::from_state(&self.0);
        // The poller passes the row as it was before flipping it to
        // `expired`; anything but `approved` resumes down the reject path.
        let expired = PendingApproval {
            status: servcat_model::ApprovalStatus::Expired,
            ..approval.clone()
        };
        let result = orchestrator::resume_after_approval(&deps, &expired, None).await;

        if let Err(err) = result {
            tracing::error!(
                approval_id = %approval.id,
                error = %err,
                "failed to resume workflow instance after approval expiry"
            );
        }
    }
}
