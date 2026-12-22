use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use servcat_approvals::{ApprovalNotifier, Mailer};
use servcat_db::Pool;

use crate::{
    audit_check::AuditWatch, config::AppConfig, connector_registry::ConnectorRegistry,
    directory::Directory, metrics::Metrics, sso::SsoService,
};

#[derive(Clone)]
pub struct AppState {
    pub pool: Pool,
    pub config: Arc<AppConfig>,
    pub connectors: Arc<ConnectorRegistry>,
    /// Signalled when a ticket is queued, so `dispatch` sends it right away
    /// instead of on its next poll.
    pub dispatch_wake: Arc<tokio::sync::Notify>,
    pub notifier: Arc<dyn ApprovalNotifier>,
    /// `None` when SMTP isn't configured -- the password-reset web/API
    /// routes then treat self-service reset as unavailable (see
    /// `web/pages/auth.rs`, `routes/auth.rs`) rather than pretending to send
    /// an email nothing will ever deliver.
    pub mailer: Option<Arc<Mailer>>,
    pub uploads_dir: PathBuf,
    pub metrics: Arc<Metrics>,
    pub audit_watch: Arc<Mutex<AuditWatch>>,
    /// `None` when Entra ID SSO env vars aren't configured -- `/auth/sso/*`
    /// routes then respond 404 instead of panicking.
    pub sso: Option<Arc<SsoService>>,
    /// Present exactly when `sso` is: it uses the same app registration.
    pub directory: Option<Arc<Directory>>,
}
