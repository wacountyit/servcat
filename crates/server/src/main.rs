mod admin_ops;
mod approval_chain;
mod approval_reminders;
mod audit_check;
mod audit_trail;
mod auth;
mod catalog_access;
mod catalog_seed;
mod child_requests;
mod client_info;
mod config;
mod connections;
mod connector_registry;
mod demo_seed;
mod directory;
mod dispatch;
mod error;
mod expiry_handler;
mod intake_files;
#[cfg(test)]
mod integration_tests;
mod login_limit;
mod metrics;
mod orchestrator;
mod request_mail;
mod request_ops;
mod retention;
mod routes;
mod routing_admin;
mod self_help;
mod sso;
mod state;
mod status_sync;
mod ticket_comments;
mod ticket_preview;
mod ticket_text;
mod timezone;
mod uploads;
mod user_admin;
mod web;
mod workflow_diff;
mod workflow_ops;

use std::{sync::Arc, time::Duration};

use servcat_db::repositories::{catalog, org_settings, users};
use servcat_model::{NewUser, Role};
use tokio::signal;
use tracing_subscriber::EnvFilter;

use crate::{
    config::AppConfig, connector_registry::ConnectorRegistry, expiry_handler::ServerExpiryHandler,
    sso::SsoService, state::AppState,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Ignore a missing .env file -- real deployments set these as actual
    // process environment variables instead.
    let _ = dotenvy::dotenv();

    let log = tracing_subscriber::fmt().with_env_filter(
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
    );
    match std::env::var("LOG_FORMAT").as_deref() {
        // One object per line, with the message's own fields at the top.
        Ok("json") => log.json().flatten_event(true).init(),
        Ok("" | "text") | Err(_) => log.init(),
        Ok(other) => anyhow::bail!("invalid LOG_FORMAT '{other}' (expected text or json)"),
    }
    metrics::start();

    let config = Arc::new(AppConfig::from_env()?);
    let pool = servcat_db::connect_and_migrate(&config.database_url).await?;

    audit_check::start(&pool, &config).await?;

    bootstrap_admin(&pool, &config).await?;
    routing_admin::ensure_default_groups(&pool).await?;
    auto_seed_catalog(&pool).await?;
    org_settings::seed_default(
        &pool,
        config.bootstrap_app_name.as_deref(),
        config.bootstrap_allow_local_signup,
    )
    .await?;

    match &config.demo_user_password {
        Some(password) if password.chars().count() >= 12 => {
            demo_seed::run(&pool, password, config.bootstrap_admin_email.as_deref()).await?;
        }
        Some(_) => tracing::warn!(
            "SEED_DEMO_DATA is set but DEMO_USER_PASSWORD is under 12 characters; skipping demo data"
        ),
        None => {}
    }

    let mailer: Option<Arc<servcat_approvals::Mailer>> = match &config.smtp {
        Some(smtp) => Some(Arc::new(servcat_approvals::Mailer::new(
            servcat_approvals::MailerConfig {
                host: smtp.host.clone(),
                port: smtp.port,
                security: smtp.security,
                username: smtp.username.clone(),
                password: smtp.password.clone(),
                from_address: smtp.from_address.clone(),
                from_name: smtp.from_name.clone(),
                app_base_url: config.app_base_url.clone(),
            },
        )?)),
        None => {
            tracing::warn!(
                "SMTP is not configured (set SMTP_HOST and SMTP_FROM_ADDRESS) -- approval \
                 notifications will only be written to the server log, and self-service \
                 password reset is disabled"
            );
            None
        }
    };

    let notifier: Arc<dyn servcat_approvals::ApprovalNotifier> = match &mailer {
        Some(mailer) => Arc::new(servcat_approvals::SmtpNotifier::new(mailer.clone())),
        None => servcat_approvals::default_notifier(),
    };

    let connectors = Arc::new(ConnectorRegistry::from_config(&config.connectors));
    connectors.reload(&pool).await?;

    let state = AppState {
        pool,
        connectors,
        dispatch_wake: Arc::new(tokio::sync::Notify::new()),
        notifier,
        mailer,
        uploads_dir: config.uploads_dir.clone(),
        metrics: Default::default(),
        audit_watch: Default::default(),
        sso: config
            .sso
            .clone()
            .map(|sso_config| Arc::new(SsoService::new(sso_config))),
        directory: config
            .sso
            .clone()
            .map(|sso_config| Arc::new(directory::Directory::new(sso_config))),
        config,
    };

    servcat_approvals::spawn_expiry_poller(
        state.pool.clone(),
        Arc::new(ServerExpiryHandler(state.clone())),
        Duration::from_secs(60),
    );

    approval_reminders::spawn(state.clone(), Duration::from_secs(15 * 60));

    dispatch::spawn(state.clone(), Duration::from_secs(15));

    connections::spawn(state.clone());
    connections::spawn_reload(state.clone());

    status_sync::spawn(state.clone(), Duration::from_secs(15));

    request_mail::spawn(state.clone(), Duration::from_secs(10));

    directory::spawn(state.clone(), Duration::from_secs(5 * 60));

    login_limit::spawn_cleanup(state.clone());

    retention::spawn(state.clone(), Duration::from_secs(60 * 60));

    audit_check::spawn(state.clone(), Duration::from_secs(24 * 60 * 60));

    if state.sso.is_none() && org_settings::get(&state.pool).await?.sso_only {
        tracing::warn!(
            "single sign-on is required but not configured (AZURE_* variables): only emergency \
             accounts can sign in"
        );
    }

    let app = routes::build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(state.config.bind_addr).await?;
    tracing::info!(addr = %state.config.bind_addr, "servcat-server listening");

    // The peer address is recorded with sign-ins (see `client_info`).
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}

/// Creates the configured bootstrap admin the first time the server starts
/// against a fresh database (no-op once any admin exists). Meant to be
/// rotated/disabled once real accounts (local or SSO) take over -- see
/// `.env.example`.
async fn bootstrap_admin(pool: &servcat_db::Pool, config: &AppConfig) -> anyhow::Result<()> {
    let (Some(email), Some(password)) = (
        &config.bootstrap_admin_email,
        &config.bootstrap_admin_password,
    ) else {
        return Ok(());
    };

    if users::get_by_email(pool, email).await?.is_some() {
        return Ok(());
    }
    if !users::list(pool, true).await?.iter().all(|u| !u.is_admin()) {
        return Ok(());
    }

    let password_hash = auth::hash_password(password)?;
    let admin = users::create(
        pool,
        &NewUser {
            email: email.clone(),
            display_name: "Bootstrap Administrator".to_string(),
            password: None,
            external_idp_subject: None,
            department_id: None,
            manager_user_id: None,
            roles: vec![Role::Admin],
            role: None,
        },
        Some(&password_hash),
    )
    .await?;

    users::mark_setup_password(pool, admin.id).await?;

    tracing::warn!(%email, "created bootstrap admin account -- rotate its password and/or disable it once real admins exist");
    Ok(())
}

/// Loads the starter IT service catalog the first time the server starts
/// against a database with no catalog items at all (no-op afterward, even
/// if every seeded item is later edited or deactivated -- see
/// `catalog_seed` for the by-slug idempotency this relies on). Attributed
/// to whichever admin account happens to exist yet; skipped entirely if
/// none does yet, same as `bootstrap_admin` requires configured
/// credentials to create one.
async fn auto_seed_catalog(pool: &servcat_db::Pool) -> anyhow::Result<()> {
    if !catalog::list(pool, true).await?.is_empty() {
        // Upgrades to an existing catalog are an explicit admin action,
        // never applied silently on a redeploy -- just point them out.
        let pending = catalog_seed::pending_upgrades(pool).await?;
        if pending > 0 {
            tracing::info!(
                pending,
                "starter catalog items have upgrades available (structured forms, self-help \
                 checklists) -- an admin can apply them with \"Load starter catalog\" on \
                 /admin/catalog; items you've customized are left alone"
            );
        }
        return Ok(());
    }
    let Some(admin) = users::list(pool, true)
        .await?
        .into_iter()
        .find(|u| u.is_admin())
    else {
        return Ok(());
    };

    let summary = catalog_seed::run(pool, admin.id).await?;
    tracing::info!(
        added = summary.added,
        upgraded = summary.upgraded,
        skipped = summary.skipped,
        "seeded starter IT service catalog"
    );
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler")
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
