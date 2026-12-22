//! Setting up connections to ticketing systems from the admin pages and API.
//! Credentials only go in: neither can read them back.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use servcat_db::repositories::connectors as repo;
use servcat_model::{TargetSystem, User};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    connector_registry::{Connection, Health, Settings},
    error::ApiError,
    state::AppState,
};

const ENTITY: &str = "connector";

/// How often connections are tried by themselves.
pub const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);

/// How soon a change made on one copy of the server is picked up by others.
const RELOAD_EVERY: Duration = Duration::from_secs(30);

pub fn spawn_reload(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RELOAD_EVERY);
        loop {
            ticker.tick().await;
            if let Err(err) = state.connectors.reload(&state.pool).await {
                tracing::error!(error = %err, "rereading ticketing connections failed");
            }
        }
    })
}

pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(CHECK_EVERY);
        loop {
            ticker.tick().await;
            for connection in state.connectors.all() {
                // A webhook's receiver might not expect to be prodded.
                if connection.enabled
                    && connection.target != TargetSystem::Webhook
                    && connection.connector.is_ok()
                {
                    let health = state.connectors.check(&connection).await;
                    if !health.ok {
                        tracing::warn!(connection = %connection.name, error = ?health.detail, "connection isn't working");
                    }
                }
            }
        }
    })
}

/// A connection without its credentials.
#[derive(Serialize)]
pub struct ConnectionView {
    /// `None` for one from the environment, which can't be changed here.
    pub id: Option<Uuid>,
    pub name: String,
    pub target_system: TargetSystem,
    pub enabled: bool,
    pub url: String,
    pub account: String,
    pub takes_webhooks: bool,
    /// Why it can't be used at all.
    pub problem: Option<String>,
    /// `None` until it has been tried.
    pub health: Option<Health>,
}

pub fn view(state: &AppState, connection: &Connection) -> ConnectionView {
    ConnectionView {
        id: connection.id,
        name: connection.name.clone(),
        target_system: connection.target,
        enabled: connection.enabled,
        url: connection.settings.shown_url(connection.target),
        account: connection.settings.account.clone(),
        takes_webhooks: connection.hook_secret().is_some(),
        problem: connection.connector.as_ref().err().cloned(),
        health: state.connectors.health(connection),
    }
}

/// When changing one, a blank credential keeps the saved one -- unless the
/// address now points at a different site, which mustn't be sent it.
#[derive(Deserialize, Default)]
pub struct ConnectionForm {
    pub name: String,
    /// Can't be changed later.
    #[serde(default)]
    pub target_system: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub app_token: String,
    #[serde(default)]
    pub hook_secret: String,
    #[serde(default)]
    pub remove_hook_secret: bool,
}

pub fn get(state: &AppState, id: Uuid) -> Result<Connection, ApiError> {
    state
        .connectors
        .all()
        .into_iter()
        .find(|c| c.id == Some(id))
        .ok_or_else(|| ApiError::NotFound("connection not found".into()))
}

fn site(url: &str) -> Option<url::Origin> {
    url::Url::parse(url).ok().map(|u| u.origin())
}

fn settings(form: &ConnectionForm, before: Option<&Settings>) -> Settings {
    let entered = |value: &str| value.trim().to_string();
    let mut new = Settings {
        url: entered(&form.url),
        account: entered(&form.account),
        token: entered(&form.token),
        app_token: entered(&form.app_token),
        hook_secret: entered(&form.hook_secret),
    };
    if let Some(before) = before {
        let keep = |new: &mut String, old: &String| {
            if new.is_empty() {
                new.clone_from(old);
            }
        };
        keep(&mut new.url, &before.url);
        if site(&new.url) == site(&before.url) {
            keep(&mut new.token, &before.token);
            keep(&mut new.app_token, &before.app_token);
        }
        if !form.remove_hook_secret {
            keep(&mut new.hook_secret, &before.hook_secret);
        }
    }
    new
}

/// Adds a connection, or changes the one with `id`, then tries it.
pub async fn save(
    state: &AppState,
    actor: &User,
    id: Option<Uuid>,
    form: &ConnectionForm,
) -> Result<(Uuid, Health), ApiError> {
    let before = id.map(|id| get(state, id)).transpose()?;
    let target = match &before {
        Some(before) => before.target,
        None => form
            .target_system
            .parse()
            .map_err(|_| ApiError::BadRequest("choose what kind of system it is".into()))?,
    };
    let name = form.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::BadRequest(
            "give it a name of up to 100 characters".into(),
        ));
    }
    let taken = state
        .connectors
        .all()
        .iter()
        .any(|c| c.id != id && c.name.to_lowercase() == name.to_lowercase());
    if taken {
        return Err(ApiError::Conflict(format!(
            "there's already a connection called \"{name}\""
        )));
    }

    let new = settings(form, before.as_ref().map(|b| &b.settings));
    let missing = new.missing(target);
    if !missing.is_empty() {
        let again = before
            .as_ref()
            .is_some_and(|b| site(&b.settings.url) != site(&new.url));
        return Err(ApiError::BadRequest(format!(
            "still needed: {}{}",
            missing.join(", "),
            if again {
                " (credentials aren't carried over to a different site)"
            } else {
                ""
            }
        )));
    }
    if !new.hook_secret.is_empty() && new.hook_secret.len() < 16 {
        return Err(ApiError::BadRequest(
            "the webhook secret must be at least 16 characters".into(),
        ));
    }
    state
        .connectors
        .egress
        .check(&new.url)
        .await
        .map_err(ApiError::BadRequest)?;

    let pool = &state.pool;
    let saved_id = id.unwrap_or_else(Uuid::new_v4);
    let sealed = state.connectors.seal(saved_id, &new);
    match &before {
        Some(_) => repo::update(pool, saved_id, name, &sealed).await?,
        None => repo::create(pool, saved_id, name, target, &sealed).await?,
    }
    state.connectors.reload(pool).await?;

    let old = before.as_ref().map(|b| &b.settings);
    let credentials_changed = old.is_none_or(|old| {
        (&old.token, &old.app_token, &old.hook_secret)
            != (&new.token, &new.app_token, &new.hook_secret)
    });
    audit_trail::record(
        pool,
        Some(actor.id),
        if before.is_some() {
            "connector.update"
        } else {
            "connector.create"
        },
        Entity::new(ENTITY, saved_id, name),
        json!({
            "target_system": target,
            "address": new.shown_url(target),
            "previous_address": old.map(|old| old.shown_url(target)),
            "address_changed": old.is_some_and(|old| old.url != new.url),
            "credentials_changed": credentials_changed,
        }),
    )
    .await?;
    let health = state.connectors.check(&get(state, saved_id)?).await;
    Ok((saved_id, health))
}

/// Turning one off stops new tickets. Those already sent are still followed.
pub async fn set_enabled(
    state: &AppState,
    actor: &User,
    id: Uuid,
    enabled: bool,
) -> Result<(), ApiError> {
    let connection = get(state, id)?;
    if connection.enabled == enabled {
        return Ok(());
    }
    if !enabled {
        let using = repo::workflows_using(&state.pool, id).await?;
        if !using.is_empty() {
            return Err(ApiError::Conflict(format!(
                "these workflows send to it: {}. Point them somewhere else first",
                using.join(", ")
            )));
        }
    }
    repo::set_enabled(&state.pool, id, enabled).await?;
    state.connectors.reload(&state.pool).await?;
    audit_trail::record(
        &state.pool,
        Some(actor.id),
        if enabled {
            "connector.enable"
        } else {
            "connector.disable"
        },
        Entity::new(ENTITY, id, &connection.name),
        json!({}),
    )
    .await
}

pub async fn delete(state: &AppState, actor: &User, id: Uuid) -> Result<(), ApiError> {
    let connection = get(state, id)?;
    if !repo::delete_unused(&state.pool, id).await? {
        return Err(ApiError::Conflict(
            "tickets or workflow versions refer to it, so it can only be turned off".into(),
        ));
    }
    state.connectors.reload(&state.pool).await?;
    audit_trail::record(
        &state.pool,
        Some(actor.id),
        "connector.delete",
        Entity::new(ENTITY, id, &connection.name),
        json!({ "target_system": connection.target }),
    )
    .await
}

/// Where a workflow sends its tickets, as forms and the API write it:
/// `jira` for the default connection, or `jira:<id>` for a certain one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destination {
    pub target: TargetSystem,
    pub connector_id: Option<Uuid>,
}

impl std::str::FromStr for Destination {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (target, id) = match text.split_once(':') {
            Some((target, id)) => (target, Some(id)),
            None => (text, None),
        };
        Ok(Destination {
            target: target.parse()?,
            connector_id: id
                .map(|id| id.parse().map_err(|_| format!("unknown connection '{id}'")))
                .transpose()?,
        })
    }
}

impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.connector_id {
            Some(id) => write!(f, "{}:{id}", self.target),
            None => write!(f, "{}", self.target),
        }
    }
}

pub struct DestinationOption {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

/// Everything a workflow could send to, for a `<select>`. `selected` stays
/// listed even if it can't be used any more.
pub fn destinations(state: &AppState, selected: &str) -> Vec<DestinationOption> {
    use crate::connector_registry::{TARGETS, target_label};
    let mut options = Vec::new();
    for target in TARGETS {
        let default = state.connectors.for_new(target, None);
        let label = match &default {
            Ok(connection) => format!("{}: default ({})", target_label(target), connection.name),
            Err(_) => format!("{} (not set up)", target_label(target)),
        };
        options.push((target.to_string(), label));
        for connection in state.connectors.all() {
            let Some(id) = connection.id.filter(|_| connection.target == target) else {
                continue;
            };
            let value = format!("{target}:{id}");
            if connection.enabled || value == selected {
                let off = if connection.enabled {
                    ""
                } else {
                    " (turned off)"
                };
                let label = format!("{}: {}{off}", target_label(target), connection.name);
                options.push((value, label));
            }
        }
    }
    options
        .into_iter()
        .map(|(value, label)| DestinationOption {
            selected: value == selected,
            value,
            label,
        })
        .collect()
}
