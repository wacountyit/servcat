use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

use servcat_approvals::SmtpSecurity;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub database_url: String,
    pub bind_addr: SocketAddr,
    pub jwt_signing_secret: String,
    /// What the audit log's hashes are keyed with. The JWT secret unless
    /// `AUDIT_LOG_KEY` is set.
    pub audit_log_key: String,
    pub access_token_ttl: Duration,
    pub refresh_token_ttl: Duration,
    pub cors_allowed_origins: Vec<String>,
    pub bootstrap_admin_email: Option<String>,
    pub bootstrap_admin_password: Option<String>,
    /// Directory uploaded org/department seals are written to and served
    /// from (see `routes::build_router`'s `/uploads` route).
    pub uploads_dir: PathBuf,
    /// Organization name to seed `org_settings` with on first startup only;
    /// change it afterwards via `PATCH /admin/settings` instead.
    pub bootstrap_app_name: Option<String>,
    /// Whether local email/password self-registration starts out enabled;
    /// only applied on first startup, same as `bootstrap_app_name`.
    pub bootstrap_allow_local_signup: bool,
    pub sso: Option<AzureSsoConfig>,
    pub connectors: ConnectorsConfig,
    /// How often to ask a ticketing system about a ticket that changed
    /// recently; quieter ones are asked about less (see `status_sync`).
    pub ticket_status_poll_seconds: i64,
    /// Whether what people write on a request is added to its ticket. A
    /// withdrawal always is.
    pub send_comments_to_tickets: bool,
    pub smtp: Option<SmtpConfig>,
    /// This deployment's own externally-reachable base URL (e.g.
    /// `https://servcat.example.com`, no trailing slash required), used
    /// to build absolute links (emails, ticket bodies) and to pick the
    /// default for `cookie_secure`. Notifications still work without it,
    /// just without a link.
    pub app_base_url: Option<String>,
    /// Whether session cookies carry `Secure`, so browsers only ever send
    /// them over HTTPS. See `cookie_secure`.
    pub cookie_secure: bool,
    /// `DEMO_USER_PASSWORD`, when `SEED_DEMO_DATA=true`: creates demo users
    /// with a working approval chain (see `demo_seed`). Dev/test only.
    pub demo_user_password: Option<String>,
    /// What a monitoring system sends to read `/metrics`, which is off
    /// without it.
    pub metrics_token: Option<String>,
}

/// SMTP relay used to email approvers when an approval is created for them
/// (`servcat_approvals::SmtpNotifier`). Only enabled if `SMTP_HOST` and
/// `SMTP_FROM_ADDRESS` are both set -- see `AppConfig::from_env`.
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: Option<u16>,
    pub security: SmtpSecurity,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from_address: String,
    pub from_name: Option<String>,
}

/// Microsoft Entra ID (Azure AD) OIDC configuration. Only enabled if every
/// field's env var is present -- see `AppConfig::from_env`.
#[derive(Debug, Clone)]
pub struct AzureSsoConfig {
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
    /// This backend's own callback URL, registered in the Azure app
    /// registration as a redirect URI (e.g. `https://servcat.example.com/auth/sso/callback`).
    pub redirect_uri: String,
    /// Where to send the browser after a successful login, with a one-time
    /// handoff code appended as `?code=...` for the frontend to exchange at
    /// `POST /auth/sso/token`. Typically the frontend's own `/auth/sso/complete` route.
    pub frontend_redirect_url: String,
    /// Where Microsoft sign-in and Graph live; government clouds have their
    /// own. No trailing slash.
    pub login_url: String,
    pub graph_url: String,
}

fn service_url(key: &str, default: &str) -> anyhow::Result<String> {
    let url = env_var(key).unwrap_or_else(|| default.into());
    let host = url::Url::parse(&url).map_err(|e| anyhow::anyhow!("invalid {key}: {e}"))?;
    // The app's own credentials are sent there.
    if host.scheme() != "https" && !matches!(host.host_str(), Some("127.0.0.1" | "localhost")) {
        anyhow::bail!("{key} must be an https:// address");
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// Credentials for outward-facing ticket connectors. Every field is
/// optional: a connector is only registered (and therefore usable by a
/// workflow's `target_system`) if its required env vars are all present.
#[derive(Debug, Clone, Default)]
pub struct ConnectorsConfig {
    pub webhook_url: Option<String>,
    pub webhook_bearer_token: Option<String>,
    pub jira_base_url: Option<String>,
    pub jira_email: Option<String>,
    pub jira_api_token: Option<String>,
    pub glpi_base_url: Option<String>,
    pub glpi_app_token: Option<String>,
    pub glpi_user_token: Option<String>,
    pub freshservice_base_url: Option<String>,
    pub freshservice_api_key: Option<String>,
    /// Shared secrets for webhooks coming in (`routes::hooks`), each off
    /// unless set.
    pub webhook_hook_secret: Option<String>,
    pub jira_hook_secret: Option<String>,
    pub freshservice_hook_secret: Option<String>,
    /// Hosts that connections set up in the admin pages may use; any public
    /// one if empty.
    pub allowed_hosts: Vec<String>,
    /// Encrypts those connections' settings.
    pub key: String,
}

/// A shared secret that lets another system in. Off unless set.
fn shared_secret(key: &str) -> anyhow::Result<Option<String>> {
    let secret = env_var(key);
    if secret.as_ref().is_some_and(|s| s.len() < 16) {
        anyhow::bail!("{key} must be at least 16 characters");
    }
    Ok(secret)
}

fn env_var(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty())
}

/// `COOKIE_SECURE` if set, otherwise on exactly when `APP_BASE_URL` is
/// https. It can't simply default to on: over plain HTTP the browser would
/// drop the cookies and signing in would silently loop back to `/login`.
fn cookie_secure(setting: Option<&str>, app_base_url: Option<&str>) -> anyhow::Result<bool> {
    match setting.map(str::to_ascii_lowercase).as_deref() {
        Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(other) => anyhow::bail!("invalid COOKIE_SECURE '{other}' (expected true or false)"),
        None => Ok(app_base_url
            .and_then(|url| url::Url::parse(url.trim()).ok())
            .is_some_and(|url| url.scheme() == "https")),
    }
}

impl AppConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url =
            env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("DATABASE_URL must be set"))?;
        let bind_addr: SocketAddr = env::var("SERVER_BIND_ADDR")
            .unwrap_or_else(|_| "0.0.0.0:8080".to_string())
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid SERVER_BIND_ADDR: {e}"))?;

        let jwt_signing_secret = env::var("JWT_SIGNING_SECRET")
            .map_err(|_| anyhow::anyhow!("JWT_SIGNING_SECRET must be set"))?;
        if jwt_signing_secret.len() < 32 {
            anyhow::bail!("JWT_SIGNING_SECRET must be at least 32 characters");
        }

        let audit_log_key = env_var("AUDIT_LOG_KEY").unwrap_or_else(|| jwt_signing_secret.clone());
        if audit_log_key.len() < 32 {
            anyhow::bail!("AUDIT_LOG_KEY must be at least 32 characters");
        }

        let connector_key = env_var("CONNECTOR_KEY").unwrap_or_else(|| jwt_signing_secret.clone());
        if connector_key.len() < 32 {
            anyhow::bail!("CONNECTOR_KEY must be at least 32 characters");
        }

        let access_token_ttl = Duration::from_secs(
            env::var("JWT_ACCESS_TOKEN_TTL_SECONDS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),
        );
        let refresh_token_ttl = Duration::from_secs(
            env::var("JWT_REFRESH_TOKEN_TTL_SECONDS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1_209_600),
        );

        let cors_allowed_origins = env::var("CORS_ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let uploads_dir =
            PathBuf::from(env::var("UPLOADS_DIR").unwrap_or_else(|_| "data/uploads".to_string()));

        let bootstrap_allow_local_signup = env::var("ALLOW_LOCAL_SIGNUP")
            .ok()
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(false);

        let sso = match (
            env_var("AZURE_TENANT_ID"),
            env_var("AZURE_CLIENT_ID"),
            env_var("AZURE_CLIENT_SECRET"),
            env_var("AZURE_REDIRECT_URI"),
            env_var("SSO_FRONTEND_REDIRECT_URL"),
        ) {
            (
                Some(tenant_id),
                Some(client_id),
                Some(client_secret),
                Some(redirect_uri),
                Some(frontend_redirect_url),
            ) => Some(AzureSsoConfig {
                tenant_id,
                client_id,
                client_secret,
                redirect_uri,
                frontend_redirect_url,
                login_url: service_url("AZURE_LOGIN_URL", "https://login.microsoftonline.com")?,
                graph_url: service_url("MICROSOFT_GRAPH_URL", "https://graph.microsoft.com")?,
            }),
            (None, None, None, None, None) => None,
            _ => {
                tracing::warn!(
                    "Entra ID SSO env vars are only partially set (need AZURE_TENANT_ID, AZURE_CLIENT_ID, \
                     AZURE_CLIENT_SECRET, AZURE_REDIRECT_URI and SSO_FRONTEND_REDIRECT_URL all together) \
                     -- SSO login is disabled"
                );
                None
            }
        };

        let smtp = match (env_var("SMTP_HOST"), env_var("SMTP_FROM_ADDRESS")) {
            (Some(host), Some(from_address)) => {
                let port = env::var("SMTP_PORT").ok().and_then(|v| v.parse().ok());
                let security = match env_var("SMTP_SECURITY").as_deref() {
                    None | Some("starttls") => SmtpSecurity::StartTls,
                    Some("tls") => SmtpSecurity::ImplicitTls,
                    Some("none") => SmtpSecurity::None,
                    Some(other) => {
                        anyhow::bail!(
                            "invalid SMTP_SECURITY '{other}' (expected 'starttls', 'tls', or 'none')"
                        );
                    }
                };
                Some(SmtpConfig {
                    host,
                    port,
                    security,
                    username: env_var("SMTP_USERNAME"),
                    password: env_var("SMTP_PASSWORD"),
                    from_address,
                    from_name: env_var("SMTP_FROM_NAME"),
                })
            }
            (None, None) => None,
            _ => {
                tracing::warn!(
                    "SMTP is only partially configured (need both SMTP_HOST and \
                     SMTP_FROM_ADDRESS) -- approval notifications will only be logged, not emailed"
                );
                None
            }
        };

        let ticket_status_poll_seconds = match env_var("TICKET_STATUS_POLL_SECONDS") {
            None => 300,
            Some(v) => v
                .parse()
                .ok()
                .filter(|n| (60..=86_400).contains(n))
                .ok_or_else(|| {
                    anyhow::anyhow!("TICKET_STATUS_POLL_SECONDS must be between 60 and 86400")
                })?,
        };
        let send_comments_to_tickets = env_var("SEND_COMMENTS_TO_TICKETS")
            .is_none_or(|v| v.eq_ignore_ascii_case("true") || v == "1");

        let app_base_url = env_var("APP_BASE_URL");
        let cookie_secure =
            cookie_secure(env_var("COOKIE_SECURE").as_deref(), app_base_url.as_deref())?;
        if !cookie_secure {
            tracing::warn!(
                "session cookies are not marked Secure -- set APP_BASE_URL to this deployment's \
                 https:// address (or COOKIE_SECURE=true) unless it is only used over plain HTTP"
            );
        }

        Ok(Self {
            database_url,
            bind_addr,
            jwt_signing_secret,
            audit_log_key,
            access_token_ttl,
            refresh_token_ttl,
            cors_allowed_origins,
            bootstrap_admin_email: env_var("BOOTSTRAP_ADMIN_EMAIL"),
            bootstrap_admin_password: env_var("BOOTSTRAP_ADMIN_PASSWORD"),
            uploads_dir,
            bootstrap_app_name: env_var("APP_NAME"),
            bootstrap_allow_local_signup,
            sso,
            ticket_status_poll_seconds,
            send_comments_to_tickets,
            smtp,
            app_base_url,
            cookie_secure,
            demo_user_password: env_var("SEED_DEMO_DATA")
                .filter(|v| v.eq_ignore_ascii_case("true"))
                .and(env_var("DEMO_USER_PASSWORD")),
            metrics_token: shared_secret("METRICS_TOKEN")?,
            connectors: ConnectorsConfig {
                webhook_url: env_var("WEBHOOK_URL"),
                webhook_bearer_token: env_var("WEBHOOK_BEARER_TOKEN"),
                jira_base_url: env_var("JIRA_BASE_URL"),
                jira_email: env_var("JIRA_EMAIL"),
                jira_api_token: env_var("JIRA_API_TOKEN"),
                glpi_base_url: env_var("GLPI_BASE_URL"),
                glpi_app_token: env_var("GLPI_APP_TOKEN"),
                glpi_user_token: env_var("GLPI_USER_TOKEN"),
                freshservice_base_url: env_var("FRESHSERVICE_BASE_URL"),
                freshservice_api_key: env_var("FRESHSERVICE_API_KEY"),
                webhook_hook_secret: shared_secret("WEBHOOK_HOOK_SECRET")?,
                jira_hook_secret: shared_secret("JIRA_HOOK_SECRET")?,
                freshservice_hook_secret: shared_secret("FRESHSERVICE_HOOK_SECRET")?,
                allowed_hosts: env_var("CONNECTOR_ALLOWED_HOSTS")
                    .map(|hosts| hosts.split(',').map(str::to_string).collect())
                    .unwrap_or_default(),
                key: connector_key,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::cookie_secure;

    #[test]
    fn cookie_secure_follows_the_base_url_unless_overridden() {
        let secure = |setting, url| cookie_secure(setting, url).unwrap();
        assert!(secure(None, Some("https://servcat.example")));
        assert!(secure(None, Some("HTTPS://servcat.example")));
        assert!(!secure(None, Some("http://10.0.0.5:8080")));
        assert!(!secure(None, None));
        assert!(secure(Some("true"), None));
        assert!(!secure(Some("False"), Some("https://servcat.example")));
        assert!(cookie_secure(Some("yes please"), None).is_err());
    }
}
