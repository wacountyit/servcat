//! Slows down password guessing. Failed sign-ins are counted three ways:
//!
//! - one account from one address: the ordinary case, and strict;
//! - one account from anywhere: guessing spread over many addresses. Looser,
//!   because a stranger can use it to keep someone else out for a while;
//! - one address against any account: trying one password on everybody.
//!   Loosest, because a whole building may share an address.
//!
//! Past a limit, each further failure blocks for twice as long, up to
//! `MAX_BLOCK`. Nothing is ever locked until an admin steps in. An address
//! nobody has an account for is treated exactly like a real one, so being
//! blocked doesn't reveal which accounts exist. SSO isn't affected.

use chrono::{Duration, Utc};
use serde_json::json;
use servcat_db::repositories::login_limits::{self, Attempt, Limit};
use servcat_model::{Timestamp, User};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    client_info::ClientInfo,
    error::ApiError,
    state::AppState,
};

const FIRST_BLOCK: Duration = Duration::minutes(1);
const MAX_BLOCK: Duration = Duration::minutes(15);

const ACCOUNT_FROM_ADDRESS: Limit = Limit {
    failures: 5,
    window: Duration::hours(24),
};
const ACCOUNT: Limit = Limit {
    failures: 20,
    window: Duration::hours(24),
};
const ADDRESS: Limit = Limit {
    failures: 100,
    window: Duration::hours(1),
};

/// 1, 2, 4, 8, then 15 minutes.
fn block_for(failures_over: i32) -> Duration {
    (FIRST_BLOCK * (1 << failures_over.clamp(0, 10))).min(MAX_BLOCK)
}

struct Key {
    id: String,
    limit: Limit,
    /// For the audit log.
    label: &'static str,
}

/// A sign-in attempt that has been let through, and counted as failed until
/// `succeeded` says otherwise.
pub struct Allowed {
    keys: Keys,
    /// The longest block this attempt starts by failing.
    block: Option<(Timestamp, &'static str)>,
}

struct Keys {
    pair: Key,
    account: Key,
    /// Absent if the server doesn't know where the request came from.
    address: Option<Key>,
}

impl Keys {
    fn new(state: &AppState, account: &str, client: &ClientInfo) -> Self {
        let address = client.limit_address().unwrap_or_default();
        let id = |kind: &str, value: &str| {
            let mut hash = Sha256::new();
            for part in [&state.config.jwt_signing_secret, kind, value] {
                hash.update((part.len() as u64).to_le_bytes());
                hash.update(part);
            }
            hex::encode(hash.finalize())
        };
        Keys {
            pair: Key {
                id: id("pair", &format!("{address} {account}")),
                limit: ACCOUNT_FROM_ADDRESS,
                label: "account_from_address",
            },
            account: Key {
                id: id("account", account),
                limit: ACCOUNT,
                label: "account",
            },
            address: (!address.is_empty()).then(|| Key {
                id: id("address", &address),
                limit: ADDRESS,
                label: "address",
            }),
        }
    }

    fn all(&self) -> impl Iterator<Item = &Key> {
        [&self.pair, &self.account].into_iter().chain(&self.address)
    }
}

/// `user` is the account behind `email`, if there is one: the database
/// matches emails loosely (case, accents), so the typed text alone would let
/// variations of one address each have an allowance.
pub async fn begin(
    state: &AppState,
    user: Option<&User>,
    email: &str,
    client: &ClientInfo,
) -> Result<Allowed, ApiError> {
    let account = user.map_or_else(|| email.trim().to_lowercase(), |u| u.id.to_string());
    let keys = Keys::new(state, &account, client);
    let now = Utc::now();
    let refuse = |until: Timestamp| ApiError::TooManyAttempts {
        retry_after_seconds: (until - now).num_seconds().max(0) as u64 + 1,
    };

    // Looked at first so that a refused attempt doesn't count against the
    // limits that would still have allowed it.
    let mut blocked = None;
    for key in keys.all() {
        blocked = blocked.max(login_limits::blocked_until(&state.pool, &key.id, now).await?);
    }
    if let Some(until) = blocked {
        return Err(refuse(until));
    }

    let mut block = None;
    for key in keys.all() {
        match login_limits::begin(&state.pool, &key.id, key.limit, now, block_for).await? {
            Attempt::Blocked { until } => return Err(refuse(until)),
            Attempt::Allowed { blocks_until } => {
                block = block.max(blocks_until.map(|until| (until, key.label)));
            }
        }
    }
    Ok(Allowed { keys, block })
}

impl Allowed {
    /// The password was right, so earlier failures on this account were
    /// probably its owner's typos. The address keeps its count: otherwise
    /// one valid account would let its owner guess at everyone else's.
    pub async fn succeeded(self, state: &AppState) -> Result<(), ApiError> {
        login_limits::clear(&state.pool, &self.keys.pair.id).await?;
        login_limits::clear(&state.pool, &self.keys.account.id).await?;
        if let Some(address) = &self.keys.address {
            login_limits::forgive_one(&state.pool, &address.id, address.limit).await?;
        }
        Ok(())
    }

    /// The error to answer a wrong password with. A block is audited once,
    /// when it starts; attempts refused during it aren't, so guessing can't
    /// flood the log.
    pub async fn failed(
        self,
        state: &AppState,
        user: Option<&User>,
        client: &ClientInfo,
    ) -> Result<ApiError, ApiError> {
        let Some((until, limit)) = self.block else {
            return Ok(ApiError::Unauthorized);
        };
        audit_trail::record(
            &state.pool,
            None,
            "auth.login.blocked",
            Entity {
                kind: "user",
                id: user.map(|u| u.id),
                name: user.map_or("(no such account)", |u| &u.display_name),
            },
            json!({ "limit": limit, "until": until, "client": client }),
        )
        .await?;
        Ok(ApiError::TooManyAttempts {
            retry_after_seconds: (until - Utc::now()).num_seconds().max(0) as u64 + 1,
        })
    }
}

/// After a password reset, which proves who they are better than a password.
pub async fn clear_account(
    state: &AppState,
    user_id: Uuid,
    client: &ClientInfo,
) -> Result<(), ApiError> {
    let keys = Keys::new(state, &user_id.to_string(), client);
    login_limits::clear(&state.pool, &keys.pair.id).await?;
    login_limits::clear(&state.pool, &keys.account.id).await?;
    Ok(())
}

pub fn spawn_cleanup(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            let now = Utc::now();
            if let Err(err) = login_limits::purge(&state.pool, now - ACCOUNT.window, now).await {
                tracing::error!(error = %err, "clearing out old sign-in counts failed");
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_double_up_to_the_maximum() {
        let minutes: Vec<i64> = [0, 1, 2, 3, 4, 5, 500]
            .map(|over| block_for(over).num_minutes())
            .into();
        assert_eq!(minutes, [1, 2, 4, 8, 15, 15, 15]);
    }
}
