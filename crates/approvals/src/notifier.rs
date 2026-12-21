use std::sync::Arc;

use async_trait::async_trait;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::authentication::Credentials,
};
use servcat_model::{PendingApproval, User};

#[derive(Debug, Clone, Copy)]
pub enum SmtpSecurity {
    /// Plaintext connection upgraded via `STARTTLS` (the common case for
    /// port 587, e.g. Microsoft 365's `smtp.office365.com`).
    StartTls,
    /// TLS from the first byte (the common case for port 465).
    ImplicitTls,
    /// No encryption at all. Only appropriate for an internal relay that's
    /// not reachable off-host/off-network (e.g. a local Exchange connector
    /// that allow-lists this server's IP instead of requiring auth).
    None,
}

#[derive(Debug, Clone)]
pub struct MailerConfig {
    pub host: String,
    pub port: Option<u16>,
    pub security: SmtpSecurity,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from_address: String,
    pub from_name: Option<String>,
    /// Base URL of this deployment (e.g. `https://servcat.example.com`, no
    /// trailing slash), used by callers that link back to a page here (an
    /// approval notification's `/approvals` link, a password-reset email's
    /// `/reset-password?token=...` link). Callers must handle it being
    /// unset themselves; `Mailer` doesn't require it.
    pub app_base_url: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum MailerBuildError {
    #[error("invalid SMTP relay configuration: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    #[error("invalid SMTP from-address: {0}")]
    FromAddress(#[from] lettre::address::AddressError),
}

#[derive(Debug, thiserror::Error)]
pub enum MailerSendError {
    #[error("invalid recipient address: {0}")]
    InvalidAddress(#[from] lettre::address::AddressError),
    #[error("failed to build email: {0}")]
    Build(#[from] lettre::error::Error),
    #[error("failed to send email: {0}")]
    Send(#[from] lettre::transport::smtp::Error),
}

/// A configured SMTP relay this deployment can send plain-text email
/// through. General-purpose -- used both by `SmtpNotifier` (approval pings)
/// and directly by the server's password-reset flow, so the relay/transport
/// setup only lives in one place.
pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    app_base_url: Option<String>,
}

impl Mailer {
    pub fn new(cfg: MailerConfig) -> Result<Self, MailerBuildError> {
        let mut builder = match cfg.security {
            SmtpSecurity::StartTls => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&cfg.host)?
            }
            SmtpSecurity::ImplicitTls => AsyncSmtpTransport::<Tokio1Executor>::relay(&cfg.host)?,
            SmtpSecurity::None => {
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&cfg.host)
            }
        };
        if let Some(port) = cfg.port {
            builder = builder.port(port);
        }
        if let (Some(username), Some(password)) = (cfg.username, cfg.password) {
            builder = builder.credentials(Credentials::new(username, password));
        }

        let from: Mailbox = match cfg.from_name {
            Some(name) => format!("{name} <{}>", cfg.from_address).parse()?,
            None => cfg.from_address.parse()?,
        };

        Ok(Self {
            transport: builder.build(),
            from,
            app_base_url: cfg.app_base_url,
        })
    }

    pub fn app_base_url(&self) -> Option<&str> {
        self.app_base_url.as_deref()
    }

    pub async fn send_plain_text(
        &self,
        to: &str,
        subject: &str,
        body: String,
    ) -> Result<(), MailerSendError> {
        let to: Mailbox = to.parse()?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body)?;
        self.transport.send(message).await?;
        Ok(())
    }
}

/// Everything a notifier needs to render a useful "you have an approval
/// waiting" message. Bundled into one struct (rather than more `&self`
/// parameters) since which fields a given implementation actually uses
/// varies -- `LoggingNotifier` logs all of it, an SMS-length notifier might
/// only use `catalog_item_name`.
pub struct NewApprovalNotification<'a> {
    pub approval: &'a PendingApproval,
    pub approver: &'a User,
    pub requester: &'a User,
    pub catalog_item_name: &'a str,
    /// The org's admin-configured display timezone (IANA name, e.g.
    /// `"America/Chicago"`, from `org_settings.timezone`), used to render
    /// `approval.expires_at` -- every stored timestamp is UTC regardless.
    pub org_timezone: &'a str,
    /// A reminder for an approval that's been waiting a while, rather than
    /// the first notice.
    pub reminder: bool,
}

/// Tells a requester their request was rejected, and why.
pub struct RejectionNotification<'a> {
    pub requester: &'a User,
    pub catalog_item_name: &'a str,
    pub step_label: &'a str,
    pub rejected_by: &'a str,
    pub reason: &'a str,
}

/// Tells an admin that tickets have been given up on and need attention.
pub struct DispatchFailureNotification<'a> {
    pub admin: &'a User,
    /// One line per ticket: which request, and what went wrong.
    pub failures: &'a [String],
}

/// Something happened to a request that `recipient` is part of.
pub struct RequestUpdateNotification<'a> {
    pub recipient: &'a User,
    pub subject: String,
    pub body: String,
    /// The page to link to, from the site root.
    pub path: String,
}

/// Renders `dt` in `tz_name`, falling back to UTC if `tz_name` isn't a
/// recognized IANA name (shouldn't happen -- `org_settings.timezone` is
/// validated on write -- but a notification must never panic over it).
fn format_local(dt: chrono::DateTime<chrono::Utc>, tz_name: &str) -> String {
    match tz_name.parse::<chrono_tz::Tz>() {
        Ok(tz) => dt
            .with_timezone(&tz)
            .format("%Y-%m-%d %H:%M %Z")
            .to_string(),
        Err(_) => dt.format("%Y-%m-%d %H:%M UTC").to_string(),
    }
}

/// Fired once when a `PendingApproval` is created. Nothing in the approval
/// flow depends on notification actually succeeding (a missed notification
/// does not block an approver from acting, since they can still see it in
/// their in-app approvals inbox) -- implementations should log and swallow
/// their own failures rather than propagate them.
#[async_trait]
pub trait ApprovalNotifier: Send + Sync {
    async fn notify_new_approval(&self, ctx: &NewApprovalNotification<'_>);

    async fn notify_rejected(&self, ctx: &RejectionNotification<'_>) {
        tracing::info!(
            requester_email = %ctx.requester.email,
            catalog_item_name = %ctx.catalog_item_name,
            step = %ctx.step_label,
            "request rejected, but no SMTP mailer is configured -- requester not emailed"
        );
    }

    async fn notify_dispatch_failed(&self, ctx: &DispatchFailureNotification<'_>) {
        tracing::error!(
            admin_email = %ctx.admin.email,
            failures = ctx.failures.len(),
            "tickets could not be sent, but no SMTP mailer is configured -- admin not emailed"
        );
    }

    async fn notify_request_update(&self, ctx: &RequestUpdateNotification<'_>) {
        tracing::info!(
            recipient_email = %ctx.recipient.email,
            subject = %ctx.subject,
            "no SMTP mailer is configured -- request update not emailed"
        );
    }
}

/// Fallback notifier used when no `Mailer` is configured. An approver's only
/// way to find out about a pending approval is then checking the in-app
/// `/approvals` inbox themselves.
pub struct LoggingNotifier;

#[async_trait]
impl ApprovalNotifier for LoggingNotifier {
    async fn notify_new_approval(&self, ctx: &NewApprovalNotification<'_>) {
        tracing::info!(
            approval_id = %ctx.approval.id,
            approver_email = %ctx.approver.email,
            requester_email = %ctx.requester.email,
            catalog_item_name = %ctx.catalog_item_name,
            step_id = %ctx.approval.step_id,
            reminder = ctx.reminder,
            "approval is pending, but no SMTP mailer is configured -- not emailed anywhere"
        );
    }
}

/// Emails the approver via a shared `Mailer` when a `PendingApproval` is
/// created for them.
pub struct SmtpNotifier {
    mailer: Arc<Mailer>,
}

impl SmtpNotifier {
    pub fn new(mailer: Arc<Mailer>) -> Self {
        Self { mailer }
    }
}

#[async_trait]
impl ApprovalNotifier for SmtpNotifier {
    async fn notify_new_approval(&self, ctx: &NewApprovalNotification<'_>) {
        let mut body = if ctx.reminder {
            format!(
                "Reminder: {}'s request for \"{}\" is still waiting on your approval.\n",
                ctx.requester.display_name, ctx.catalog_item_name
            )
        } else {
            format!(
                "{} requested \"{}\" and it is now waiting on your approval.\n",
                ctx.requester.display_name, ctx.catalog_item_name
            )
        };
        if let Some(expires_at) = ctx.approval.expires_at {
            body.push_str(&format!(
                "This request will automatically be rejected on {} if it isn't decided before then.\n",
                format_local(expires_at, ctx.org_timezone)
            ));
        }
        if let Some(base_url) = self.mailer.app_base_url() {
            body.push_str(&format!(
                "\nDecide it here: {}/approvals\n",
                base_url.trim_end_matches('/')
            ));
        }

        if let Err(err) = self
            .mailer
            .send_plain_text(
                &ctx.approver.email,
                &format!(
                    "{}: {}",
                    if ctx.reminder {
                        "Approval reminder"
                    } else {
                        "Approval needed"
                    },
                    ctx.catalog_item_name
                ),
                body,
            )
            .await
        {
            tracing::error!(
                error = %err,
                approval_id = %ctx.approval.id,
                approver_email = %ctx.approver.email,
                "failed to send approval notification email"
            );
        }
    }

    async fn notify_rejected(&self, ctx: &RejectionNotification<'_>) {
        let mut body = format!(
            "Your request for \"{}\" was not approved at the {} step by {}.\n\nReason: {}\n",
            ctx.catalog_item_name, ctx.step_label, ctx.rejected_by, ctx.reason
        );
        if let Some(base_url) = self.mailer.app_base_url() {
            body.push_str(&format!(
                "\nSee your requests: {}/requests\n",
                base_url.trim_end_matches('/')
            ));
        }
        if let Err(err) = self
            .mailer
            .send_plain_text(
                &ctx.requester.email,
                &format!("Request not approved: {}", ctx.catalog_item_name),
                body,
            )
            .await
        {
            tracing::error!(
                error = %err,
                requester_email = %ctx.requester.email,
                "failed to send rejection notification email"
            );
        }
    }

    async fn notify_dispatch_failed(&self, ctx: &DispatchFailureNotification<'_>) {
        let count = ctx.failures.len();
        let subject = if count == 1 {
            "ServCat: a request couldn't be sent to IT".to_string()
        } else {
            format!("ServCat: {count} requests couldn't be sent to IT")
        };
        let mut body = String::from(
            "ServCat has stopped trying to create a ticket for the following. Nobody in IT will \
             see these until they are fixed and re-sent.\n\n",
        );
        for failure in ctx.failures {
            body.push_str(&format!("- {failure}\n"));
        }
        if let Some(base_url) = self.mailer.app_base_url() {
            body.push_str(&format!(
                "\nFix and re-send: {}/admin/dispatch\n",
                base_url.trim_end_matches('/')
            ));
        }
        if let Err(err) = self
            .mailer
            .send_plain_text(&ctx.admin.email, &subject, body)
            .await
        {
            tracing::error!(error = %err, admin_email = %ctx.admin.email, "failed to send dispatch failure email");
        }
    }

    async fn notify_request_update(&self, ctx: &RequestUpdateNotification<'_>) {
        let mut body = ctx.body.clone();
        if let Some(base_url) = self.mailer.app_base_url() {
            body.push_str(&format!(
                "\nOpen it in ServCat: {}{}\n",
                base_url.trim_end_matches('/'),
                ctx.path
            ));
        }
        if let Err(err) = self
            .mailer
            .send_plain_text(&ctx.recipient.email, &ctx.subject, body)
            .await
        {
            tracing::error!(error = %err, recipient_email = %ctx.recipient.email, "failed to send request update email");
        }
    }
}
