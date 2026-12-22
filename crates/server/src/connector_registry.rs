//! The ticketing systems this server can send to: one of each kind from the
//! environment, and any number set up in the admin pages (`connections`),
//! whose settings are stored encrypted.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use chrono::Utc;
use rand::RngCore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use servcat_connectors::{
    Egress, FreshserviceConnector, GlpiConnector, JiraConnector, TicketConnector, WebhookConnector,
};
use servcat_db::{Pool, repositories::connectors as repo};
use servcat_model::{TargetSystem, Ticket, Timestamp};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{config::ConnectorsConfig, error::ApiError};

pub const TARGETS: [TargetSystem; 4] = [
    TargetSystem::Jira,
    TargetSystem::Glpi,
    TargetSystem::Freshservice,
    TargetSystem::Webhook,
];

pub fn target_label(target: TargetSystem) -> &'static str {
    match target {
        TargetSystem::Jira => "Jira",
        TargetSystem::Glpi => "GLPI",
        TargetSystem::Freshservice => "Freshservice",
        TargetSystem::Webhook => "Webhook",
    }
}

/// A connection's address and credentials. What each is for depends on the
/// target; blank means not set. Never shown or logged.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub url: String,
    /// Jira: the account's email.
    pub account: String,
    /// Jira's API token, GLPI's user token, Freshservice's API key, or a
    /// webhook's bearer token.
    pub token: String,
    /// GLPI only.
    pub app_token: String,
    /// What webhooks coming in from it are signed with.
    pub hook_secret: String,
}

impl Settings {
    /// Labels of the fields `target` can't do without that are blank.
    pub fn missing(&self, target: TargetSystem) -> Vec<&'static str> {
        let needed: &[(&str, &'static str)] = match target {
            TargetSystem::Jira => &[
                (&self.url, "address"),
                (&self.account, "account email"),
                (&self.token, "API token"),
            ],
            TargetSystem::Glpi => &[
                (&self.url, "address"),
                (&self.token, "user token"),
                (&self.app_token, "app token"),
            ],
            TargetSystem::Freshservice => &[(&self.url, "address"), (&self.token, "API key")],
            TargetSystem::Webhook => &[(&self.url, "address")],
        };
        needed
            .iter()
            .filter(|(value, _)| value.is_empty())
            .map(|(_, label)| *label)
            .collect()
    }

    fn connect(
        &self,
        target: TargetSystem,
        client: Option<reqwest::Client>,
    ) -> Arc<dyn TicketConnector> {
        let s = self.clone();
        macro_rules! with {
            ($connector:expr) => {
                match client {
                    Some(client) => Arc::new($connector.with_client(client)),
                    None => Arc::new($connector),
                }
            };
        }
        match target {
            TargetSystem::Jira => with!(JiraConnector::new(s.url, s.account, s.token)),
            TargetSystem::Glpi => with!(GlpiConnector::new(s.url, s.app_token, s.token)),
            TargetSystem::Freshservice => with!(FreshserviceConnector::new(s.url, s.token)),
            TargetSystem::Webhook => with!(WebhookConnector::new(
                s.url,
                Some(s.token).filter(|t| !t.is_empty())
            )),
        }
    }

    /// The address as it can be shown: a webhook's may itself be a secret.
    pub fn shown_url(&self, target: TargetSystem) -> String {
        if target != TargetSystem::Webhook {
            return self.url.clone();
        }
        url::Url::parse(&self.url)
            .ok()
            .and_then(|u| Some(format!("{}://{}/…", u.scheme(), u.host_str()?)))
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct Connection {
    /// `None` for one from the environment.
    pub id: Option<Uuid>,
    pub name: String,
    pub target: TargetSystem,
    pub enabled: bool,
    pub settings: Settings,
    /// Or why it can't be used.
    pub connector: Result<Arc<dyn TicketConnector>, String>,
}

impl Connection {
    pub fn hook_secret(&self) -> Option<&str> {
        Some(self.settings.hook_secret.as_str()).filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Health {
    pub checked_at: Timestamp,
    pub ok: bool,
    /// What went wrong, or what the target said about itself.
    pub detail: Option<String>,
}

/// Turns settings into what's stored, and back.
struct Vault(LessSafeKey);

impl Vault {
    fn new(key: &str) -> Self {
        // Hashed with a label, so it's a key of its own even when the
        // secret it comes from is also used elsewhere.
        let digest = Sha256::new()
            .chain_update(b"servcat connector settings v1\0")
            .chain_update(key.as_bytes())
            .finalize();
        let key = UnboundKey::new(&AES_256_GCM, &digest).expect("a SHA-256 digest is 32 bytes");
        Vault(LessSafeKey::new(key))
    }

    /// Tied to `id`, so one connection's can't be passed off as another's.
    fn seal(&self, id: Uuid, settings: &Settings) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let mut data = serde_json::to_vec(settings).expect("Settings always serializes");
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(id.as_bytes()),
                &mut data,
            )
            .expect("settings are far below the size limit");
        [nonce.as_slice(), &data].concat()
    }

    fn open(&self, id: Uuid, sealed: &[u8]) -> Option<Settings> {
        let (nonce, data) = sealed.split_at_checked(NONCE_LEN)?;
        let mut data = data.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let plain = self
            .0
            .open_in_place(nonce, Aad::from(id.as_bytes()), &mut data)
            .ok()?;
        serde_json::from_slice(plain).ok()
    }
}

pub struct ConnectorRegistry {
    builtin: Vec<Connection>,
    /// Oldest first.
    saved: RwLock<Vec<Connection>>,
    /// What `saved` was made from.
    rows: RwLock<Vec<repo::ConnectorRow>>,
    health: RwLock<HashMap<(TargetSystem, Option<Uuid>), Health>>,
    pub egress: Egress,
    vault: Vault,
}

impl ConnectorRegistry {
    /// Only has the environment's until `reload` is called.
    pub fn from_config(config: &ConnectorsConfig) -> Self {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let builtin = [
            (
                TargetSystem::Jira,
                Settings {
                    url: text(&config.jira_base_url),
                    account: text(&config.jira_email),
                    token: text(&config.jira_api_token),
                    hook_secret: text(&config.jira_hook_secret),
                    ..Default::default()
                },
            ),
            (
                TargetSystem::Glpi,
                Settings {
                    url: text(&config.glpi_base_url),
                    token: text(&config.glpi_user_token),
                    app_token: text(&config.glpi_app_token),
                    ..Default::default()
                },
            ),
            (
                TargetSystem::Freshservice,
                Settings {
                    url: text(&config.freshservice_base_url),
                    token: text(&config.freshservice_api_key),
                    hook_secret: text(&config.freshservice_hook_secret),
                    ..Default::default()
                },
            ),
            (
                TargetSystem::Webhook,
                Settings {
                    url: text(&config.webhook_url),
                    token: text(&config.webhook_bearer_token),
                    hook_secret: text(&config.webhook_hook_secret),
                    ..Default::default()
                },
            ),
        ]
        .into_iter()
        // A webhook secret alone still counts: it takes in reports.
        .filter(|(target, s)| s.missing(*target).is_empty() || !s.hook_secret.is_empty())
        .map(|(target, settings)| Connection {
            id: None,
            name: format!("{} (from .env)", target_label(target)),
            target,
            enabled: true,
            connector: if settings.missing(target).is_empty() {
                Ok(settings.connect(target, None))
            } else {
                Err("its connection settings are missing".into())
            },
            settings,
        })
        .collect();
        Self {
            builtin,
            saved: Default::default(),
            rows: Default::default(),
            health: Default::default(),
            egress: Egress::new(config.allowed_hosts.clone()),
            vault: Vault::new(&config.key),
        }
    }

    /// Reads the saved connections again, in case one has changed here or on
    /// another copy of the server.
    pub async fn reload(&self, pool: &Pool) -> Result<(), ApiError> {
        let rows = repo::list(pool).await?;
        if rows == *self.rows.read().unwrap() {
            return Ok(());
        }
        let saved = rows
            .iter()
            .cloned()
            .map(|row| {
                let settings = self.vault.open(row.id, &row.config_enc);
                let connector = match &settings {
                    Some(settings) => self
                        .egress
                        .client(&settings.url)
                        .map(|client| settings.connect(row.target_system, Some(client))),
                    None => Err("its saved credentials can't be read, because CONNECTOR_KEY (or \
                                 JWT_SIGNING_SECRET) has changed. Enter them again"
                        .into()),
                };
                if let Err(err) = &connector {
                    tracing::warn!(connection = %row.name, error = %err, "connection can't be used");
                }
                Connection {
                    id: Some(row.id),
                    name: row.name,
                    target: row.target_system,
                    enabled: row.is_enabled,
                    settings: settings.unwrap_or_default(),
                    connector,
                }
            })
            .collect();
        *self.saved.write().unwrap() = saved;
        *self.rows.write().unwrap() = rows;
        Ok(())
    }

    pub fn seal(&self, id: Uuid, settings: &Settings) -> Vec<u8> {
        self.vault.seal(id, settings)
    }

    /// The environment's, then the saved ones.
    pub fn all(&self) -> Vec<Connection> {
        let saved = self.saved.read().unwrap();
        self.builtin.iter().chain(saved.iter()).cloned().collect()
    }

    /// Exactly this one, whether or not it's enabled. No id means the
    /// environment's.
    pub fn find(&self, target: TargetSystem, id: Option<Uuid>) -> Option<Connection> {
        self.all()
            .into_iter()
            .find(|c| c.target == target && c.id == id)
    }

    /// What a workflow that names `target`, and maybe one of its
    /// connections, sends new tickets through: by default the
    /// environment's, or without one the oldest saved.
    pub fn for_new(&self, target: TargetSystem, id: Option<Uuid>) -> Result<Connection, String> {
        let found = match id {
            Some(_) => self.find(target, id),
            None => self.all().into_iter().find(|c| {
                c.target == target && c.enabled && (c.id.is_some() || c.connector.is_ok())
            }),
        };
        let Some(found) = found else {
            return Err(not_set_up(target));
        };
        if !found.enabled {
            return Err(format!("the connection \"{}\" is turned off", found.name));
        }
        match &found.connector {
            Ok(_) => Ok(found),
            Err(err) => Err(format!(
                "the connection \"{}\" can't be used: {err}",
                found.name
            )),
        }
    }

    /// The connection an existing ticket went, or is going, through.
    pub fn for_ticket(&self, ticket: &Ticket) -> Result<Arc<dyn TicketConnector>, String> {
        let target = ticket
            .target_system
            .ok_or_else(|| "the ticket has no target system".to_string())?;
        let mut found = self.find(target, ticket.connector_id);
        if ticket.connector_id.is_none() && found.as_ref().is_none_or(|c| c.connector.is_err()) {
            // Sent through the environment's, whose settings have since
            // moved here. Only the same site will do.
            found = self.all().into_iter().find(|c| {
                c.target == target
                    && c.id.is_some()
                    && ticket.external_ticket_url.as_ref().is_some_and(|url| {
                        let site = c.settings.url.trim_end_matches('/');
                        !site.is_empty() && url.starts_with(&format!("{site}/"))
                    })
            });
        }
        found.ok_or_else(|| not_set_up(target))?.connector
    }

    /// What webhooks from a connection are signed with, if they're accepted.
    pub fn hook_secret(&self, target: TargetSystem, id: Option<Uuid>) -> Option<String> {
        Some(self.find(target, id)?.hook_secret()?.to_string())
    }

    /// Whether a ticket's target can be asked how it's getting on.
    pub fn can_check_status(&self, ticket: &Ticket) -> bool {
        self.for_ticket(ticket).is_ok_and(|c| c.reports_status())
    }

    /// Whether ServCat will hear how a ticket is getting on, by asking or by
    /// being told.
    pub fn follows_status(&self, ticket: &Ticket) -> bool {
        self.can_check_status(ticket)
            || ticket.target_system.is_some_and(|target| {
                target == TargetSystem::Webhook
                    && self.hook_secret(target, ticket.connector_id).is_some()
            })
    }

    /// Tries a connection and remembers how it went.
    pub async fn check(&self, connection: &Connection) -> Health {
        let result = match &connection.connector {
            Ok(connector) => connector.check().await.map_err(|err| err.to_string()),
            Err(err) => Err(err.clone()),
        };
        let health = Health {
            checked_at: Utc::now(),
            ok: result.is_ok(),
            detail: result
                .unwrap_or_else(Some)
                .map(|d| d.chars().take(500).collect()),
        };
        self.health
            .write()
            .unwrap()
            .insert((connection.target, connection.id), health.clone());
        health
    }

    pub fn health(&self, connection: &Connection) -> Option<Health> {
        let health = self.health.read().unwrap();
        health.get(&(connection.target, connection.id)).cloned()
    }
}

fn not_set_up(target: TargetSystem) -> String {
    format!("{target} isn't set up on this server (its connection settings are missing)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_settings_only_open_with_the_same_key_and_id() {
        let vault = Vault::new("a key");
        let settings = Settings {
            url: "https://example.com".into(),
            token: "secret-token".into(),
            ..Default::default()
        };
        let id = Uuid::new_v4();
        let sealed = vault.seal(id, &settings);
        assert!(!sealed.windows(12).any(|w| w == b"secret-token"));
        assert_ne!(sealed, vault.seal(id, &settings));
        assert!(vault.open(id, &sealed) == Some(settings));
        assert!(vault.open(Uuid::new_v4(), &sealed).is_none());
        assert!(Vault::new("another").open(id, &sealed).is_none());
        let mut changed = sealed.clone();
        changed[20] ^= 1;
        assert!(vault.open(id, &changed).is_none());
        assert!(vault.open(id, &sealed[..5]).is_none());
    }

    /// If this fails, saved connections can't be read after an upgrade.
    #[test]
    fn settings_sealed_by_an_earlier_version_still_open() {
        let sealed = hex::decode("624ad3befb6bfd400163d3a2f79e02376beeda598a74b32d791e92043006edd20306d722770f71a6122b316af85f37161ac1b701878dc09e661f260e6f0209ba06c7dbc527651645b7050467c16cd5622183082fc7e33b46038ffccaeb04dcac81b8f3b70a37d085e40476344b07523042d6ee22983b193d174a95187d").unwrap();
        let settings = Vault::new("a key")
            .open(Uuid::from_u128(7), &sealed)
            .unwrap();
        assert_eq!(settings.url, "https://example.com");
        assert_eq!(settings.token, "secret-token");
    }
}
