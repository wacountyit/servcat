mod error;
mod notifier;
mod poller;
mod resolution;
mod service;

pub use error::{ApprovalsError, RoutingProblem};
pub use notifier::{
    ApprovalNotifier, DispatchFailureNotification, LoggingNotifier, Mailer, MailerBuildError,
    MailerConfig, MailerSendError, NewApprovalNotification, RejectionNotification,
    RequestUpdateNotification, SmtpNotifier, SmtpSecurity,
};
pub use poller::{ExpiredApprovalHandler, spawn_expiry_poller};
pub use resolution::{
    ApproverTarget, ResolvedApprovers, RoutedVia, resolve, resolve_direct, setup_problems,
};
pub use service::{
    create_approvals, create_for_instance, decide, default_notifier, item_name, notify, notify_user,
};
