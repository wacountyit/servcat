use std::{collections::HashMap, sync::Arc};

use servcat_connectors::{
    FreshserviceConnector, GlpiConnector, JiraConnector, TicketConnector, WebhookConnector,
};
use servcat_model::TargetSystem;

use crate::config::ConnectorsConfig;

/// Which target systems this deployment can actually dispatch to, built once
/// at startup from whichever connector credentials are present in the
/// environment. A workflow whose `target_system` has no matching entry here
/// fails dispatch with a clear configuration error rather than a panic.
pub struct ConnectorRegistry {
    connectors: HashMap<TargetSystem, Arc<dyn TicketConnector>>,
    hook_secrets: HashMap<TargetSystem, String>,
}

impl ConnectorRegistry {
    pub fn from_config(config: &ConnectorsConfig) -> Self {
        let mut connectors: HashMap<TargetSystem, Arc<dyn TicketConnector>> = HashMap::new();

        if let Some(url) = &config.webhook_url {
            connectors.insert(
                TargetSystem::Webhook,
                Arc::new(WebhookConnector::new(
                    url.clone(),
                    config.webhook_bearer_token.clone(),
                )),
            );
        }

        if let (Some(base_url), Some(email), Some(api_token)) = (
            &config.jira_base_url,
            &config.jira_email,
            &config.jira_api_token,
        ) {
            connectors.insert(
                TargetSystem::Jira,
                Arc::new(JiraConnector::new(
                    base_url.clone(),
                    email.clone(),
                    api_token.clone(),
                )),
            );
        }

        if let (Some(base_url), Some(app_token), Some(user_token)) = (
            &config.glpi_base_url,
            &config.glpi_app_token,
            &config.glpi_user_token,
        ) {
            connectors.insert(
                TargetSystem::Glpi,
                Arc::new(GlpiConnector::new(
                    base_url.clone(),
                    app_token.clone(),
                    user_token.clone(),
                )),
            );
        }

        if let (Some(base_url), Some(api_key)) =
            (&config.freshservice_base_url, &config.freshservice_api_key)
        {
            connectors.insert(
                TargetSystem::Freshservice,
                Arc::new(FreshserviceConnector::new(
                    base_url.clone(),
                    api_key.clone(),
                )),
            );
        }

        for target in [
            TargetSystem::Webhook,
            TargetSystem::Jira,
            TargetSystem::Glpi,
            TargetSystem::Freshservice,
        ] {
            if !connectors.contains_key(&target) {
                tracing::info!(?target, "no connector configured for target system");
            }
        }

        let hook_secrets = [
            (TargetSystem::Webhook, &config.webhook_hook_secret),
            (TargetSystem::Jira, &config.jira_hook_secret),
            (TargetSystem::Freshservice, &config.freshservice_hook_secret),
        ]
        .into_iter()
        .filter_map(|(target, secret)| Some((target, secret.clone()?)))
        .collect();

        Self {
            connectors,
            hook_secrets,
        }
    }

    pub fn get(&self, target: TargetSystem) -> Option<Arc<dyn TicketConnector>> {
        self.connectors.get(&target).cloned()
    }

    /// What webhooks from `target` are signed with, if they're accepted.
    pub fn hook_secret(&self, target: TargetSystem) -> Option<&str> {
        self.hook_secrets.get(&target).map(String::as_str)
    }

    /// Whether `target` can be asked how a ticket is getting on.
    pub fn can_check_status(&self, target: TargetSystem) -> bool {
        self.connectors
            .get(&target)
            .is_some_and(|c| c.reports_status())
    }

    /// Whether ServCat will hear how a ticket in `target` is getting on,
    /// by asking or by being told.
    pub fn follows_status(&self, target: TargetSystem) -> bool {
        self.can_check_status(target)
            || (target == TargetSystem::Webhook && self.hook_secrets.contains_key(&target))
    }
}
