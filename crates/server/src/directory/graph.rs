//! Reading people from Microsoft Graph with the app's own credentials (the
//! ones sign-in uses). Needs the `User.Read.All` application permission.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use reqwest::{StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};

use crate::config::AzureSsoConfig;

const SELECT: &str = "id,mail,userPrincipalName,displayName,department,jobTitle,accountEnabled";
const PAGE_SIZE: u32 = 999;
/// Far more than any one organization; stops a paging loop.
const MAX_PAGES: usize = 1000;
const ATTEMPTS: u32 = 4;
const LONGEST_WAIT: u64 = 30;

/// Someone in Entra ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    /// Their address, or failing that, their sign-in name.
    pub email: Option<String>,
    pub sign_in_name: Option<String>,
    pub name: String,
    pub department: Option<String>,
    pub job_title: Option<String>,
    pub enabled: bool,
    pub manager_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPerson {
    id: String,
    mail: Option<String>,
    user_principal_name: Option<String>,
    display_name: Option<String>,
    department: Option<String>,
    job_title: Option<String>,
    /// Left out means Graph wouldn't say, which must not read as disabled.
    account_enabled: Option<bool>,
    manager: Option<RawManager>,
}

#[derive(Deserialize)]
struct RawManager {
    id: String,
}

impl From<RawPerson> for Person {
    fn from(raw: RawPerson) -> Self {
        let text = |value: Option<String>| {
            value
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let sign_in_name = text(raw.user_principal_name);
        let email = text(raw.mail).or_else(|| sign_in_name.clone());
        Person {
            id: raw.id.to_lowercase(),
            name: text(raw.display_name)
                .or_else(|| email.clone())
                .unwrap_or_else(|| raw.id.clone()),
            email,
            sign_in_name,
            department: text(raw.department),
            job_title: text(raw.job_title),
            enabled: raw.account_enabled.unwrap_or(true),
            manager_id: raw.manager.map(|m| m.id.to_lowercase()),
        }
    }
}

/// Everyone, and whether Microsoft let us see who their managers are.
#[derive(Debug, Clone)]
pub struct People {
    pub people: Vec<Person>,
    pub managers_read: bool,
}

/// Its message is written for an admin.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct GraphError {
    pub message: String,
    status: Option<StatusCode>,
}

impl GraphError {
    pub fn new(message: impl Into<String>) -> Self {
        GraphError {
            message: message.into(),
            status: None,
        }
    }
}

#[derive(Deserialize)]
struct Page {
    value: Vec<RawPerson>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

pub struct GraphClient {
    config: AzureSsoConfig,
    http: reqwest::Client,
    token: Mutex<Option<(String, Instant)>>,
}

impl GraphClient {
    pub fn new(config: AzureSsoConfig) -> Self {
        GraphClient {
            config,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(60))
                // A redirect would take the token somewhere else.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("HTTP client with static settings always builds"),
            token: Mutex::new(None),
        }
    }

    pub async fn everyone(&self) -> Result<People, GraphError> {
        // Microsoft's documentation disagrees with itself on whether an app
        // may read managers, so being refused them isn't the end.
        match self.list(true).await {
            Ok(people) => Ok(People {
                people,
                managers_read: true,
            }),
            Err(refused) if refused.status.is_some_and(|s| s.is_client_error()) => Ok(People {
                people: self.list(false).await?,
                managers_read: false,
            }),
            Err(err) => Err(err),
        }
    }

    async fn list(&self, with_managers: bool) -> Result<Vec<Person>, GraphError> {
        let root = format!("{}/v1.0/users", self.config.graph_url);
        let mut query = vec![
            ("$select", SELECT.to_string()),
            ("$top", PAGE_SIZE.to_string()),
        ];
        if with_managers {
            query.push(("$expand", "manager($select=id)".into()));
        }
        let mut next = Some(
            url::Url::parse_with_params(&root, &query)
                .map_err(|e| GraphError::new(format!("invalid Graph address: {e}")))?
                .to_string(),
        );
        let mut people = Vec::new();
        for _ in 0..MAX_PAGES {
            let Some(url) = next.take() else {
                return Ok(people);
            };
            if !url.starts_with(&format!("{}/", self.config.graph_url)) {
                return Err(GraphError::new(
                    "Microsoft Graph sent an unexpected address",
                ));
            }
            let page: Page = self
                .get(&url)
                .await?
                .ok_or_else(|| GraphError::new("Microsoft Graph has no list of users"))?;
            people.extend(page.value.into_iter().map(Person::from));
            next = page.next_link;
        }
        // Acting on part of the list would deactivate everyone after it.
        Err(GraphError::new(
            "Microsoft Graph's list of users never ended",
        ))
    }

    /// `None` if there's nobody by that id (any more).
    pub async fn person(&self, id: &str) -> Result<Option<Person>, GraphError> {
        let get = async |expand: &str| {
            let mut url = url::Url::parse(&self.config.graph_url)
                .map_err(|e| GraphError::new(format!("invalid Graph address: {e}")))?;
            url.path_segments_mut()
                .map_err(|_| GraphError::new("invalid Graph address"))?
                .pop_if_empty()
                .extend(["v1.0", "users", id]);
            url.set_query(Some(&format!("$select={SELECT}{expand}")));
            self.get::<RawPerson>(url.as_str()).await
        };
        let raw = match get("&$expand=manager($select=id)").await {
            Err(refused) if refused.status.is_some_and(|s| s.is_client_error()) => get("").await,
            other => other,
        }?;
        Ok(raw.map(Person::from))
    }

    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>, GraphError> {
        let mut attempt = 1;
        loop {
            let token = self.token().await?;
            let response = self.http.get(url).bearer_auth(token).send().await;
            let wait = match response {
                Ok(response) if response.status().is_success() => {
                    return response.json().await.map(Some).map_err(|e| {
                        tracing::error!(error = %e, "unexpected answer from Microsoft Graph");
                        GraphError::new("Microsoft Graph's answer couldn't be understood")
                    });
                }
                Ok(response) if response.status() == StatusCode::NOT_FOUND => return Ok(None),
                Ok(response) => {
                    let status = response.status();
                    let retry_after = response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
                    let body = response.text().await.unwrap_or_default();
                    if status == StatusCode::UNAUTHORIZED {
                        *self.token.lock().unwrap() = None;
                    }
                    let worth_retrying = status == StatusCode::UNAUTHORIZED
                        || status == StatusCode::TOO_MANY_REQUESTS
                        || status.is_server_error();
                    if !worth_retrying || attempt == ATTEMPTS {
                        tracing::error!(%status, %body, "Microsoft Graph refused a request");
                        return Err(refusal(status));
                    }
                    retry_after
                }
                Err(e) => {
                    if attempt == ATTEMPTS {
                        tracing::error!(error = %e, "Microsoft Graph couldn't be reached");
                        return Err(GraphError::new("Microsoft Graph couldn't be reached"));
                    }
                    None
                }
            };
            let wait = wait.unwrap_or(1 << (attempt - 1)).min(LONGEST_WAIT);
            tokio::time::sleep(Duration::from_secs(wait)).await;
            attempt += 1;
        }
    }

    async fn token(&self) -> Result<String, GraphError> {
        if let Some((token, expires)) = &*self.token.lock().unwrap()
            && Instant::now() < *expires
        {
            return Ok(token.clone());
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.config.login_url, self.config.tenant_id
        );
        let scope = format!("{}/.default", self.config.graph_url);
        let response = self
            .http
            .post(url)
            .form(&[
                ("client_id", self.config.client_id.as_str()),
                ("client_secret", self.config.client_secret.as_str()),
                ("grant_type", "client_credentials"),
                ("scope", scope.as_str()),
            ])
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Entra ID couldn't be reached for a Graph token");
                GraphError::new("Microsoft's sign-in service couldn't be reached")
            })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            tracing::error!(%status, %body, "Entra ID refused a Graph token");
            return Err(GraphError::new(
                "Microsoft didn't accept ServCat's own credentials. Check that \
                 AZURE_CLIENT_SECRET hasn't expired; the server log has Microsoft's reason",
            ));
        }
        let token: Token = response.json().await.map_err(|e| {
            tracing::error!(error = %e, "unexpected token answer from Entra ID");
            GraphError::new("Microsoft's sign-in service gave an unexpected answer")
        })?;
        let lasts = Duration::from_secs(token.expires_in.saturating_sub(120));
        *self.token.lock().unwrap() = Some((token.access_token.clone(), Instant::now() + lasts));
        Ok(token.access_token)
    }
}

fn refusal(status: StatusCode) -> GraphError {
    let message = match status {
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => {
            "Microsoft won't let ServCat read the directory. Its app registration needs the \
             Microsoft Graph application permission User.Read.All, with admin consent"
                .into()
        }
        StatusCode::TOO_MANY_REQUESTS => {
            "Microsoft Graph is limiting requests; try again later".into()
        }
        _ => format!("Microsoft Graph answered {status}; the server log has its reason"),
    };
    GraphError {
        message,
        status: Some(status),
    }
}
