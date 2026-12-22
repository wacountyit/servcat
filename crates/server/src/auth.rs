use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{RequestPartsExt, extract::FromRequestParts, http::request::Parts};
use axum_extra::TypedHeader;
use axum_extra::headers::{Authorization, authorization::Bearer};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use servcat_db::{
    Pool,
    repositories::{org_settings, users},
};
use servcat_model::{Role, User, UserProfile};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    client_info::ClientInfo,
    error::ApiError,
    login_limit,
    state::AppState,
};

/// Response shape for every route that hands out a fresh session: local
/// login/refresh (`routes/auth.rs`) and the SSO handoff-code exchange
/// (`routes/sso.rs`).
#[derive(Serialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub user: UserProfile,
}

pub async fn issue_token_pair(state: &AppState, user: &User) -> Result<(String, String), ApiError> {
    let access_token = issue_access_token(&state.config, user)?;
    let refresh_token = create_session(&state.pool, &state.config, user.id, None, None).await?;
    Ok((access_token, refresh_token))
}

/// Local email/password authentication, shared by the JSON API's
/// `POST /auth/login` and the web UI's `POST /login`. Returns the same
/// generic `Unauthorized` whether the email doesn't exist, has no local
/// password (SSO-only), is deactivated, or the password is wrong -- avoids
/// confirming to a caller which emails have accounts. Repeated failures get
/// `TooManyAttempts` (see `login_limit`), even with the right password.
pub async fn authenticate_local(
    state: &AppState,
    email: &str,
    password: &str,
    client: &ClientInfo,
) -> Result<User, ApiError> {
    let pool = &state.pool;
    let user = users::get_by_email(pool, email).await?;
    let attempt = login_limit::begin(state, user.as_ref(), email, client).await?;
    let failure = match &user {
        None => Some("unknown_email"),
        Some(user) if !user.is_active => Some("deactivated"),
        Some(user) => match &user.password_hash {
            None => Some("no_local_password"),
            Some(hash) if !verify_password(password, hash)? => Some("wrong_password"),
            Some(_) if !password_allowed(pool, user).await? => Some("sso_required"),
            Some(_) => None,
        },
    };
    match (user, failure) {
        (Some(user), None) => {
            attempt.succeeded(state).await?;
            audit_trail::record_login(pool, &user, "password", client).await?;
            Ok(user)
        }
        (user, reason) => {
            let reason = reason.unwrap_or("unknown_email");
            audit_trail::record_failed_login(pool, user.as_ref(), email, reason, client).await?;
            Err(attempt.failed(state, user.as_ref(), client).await?)
        }
    }
}

/// Whether `user` may use a password: always, unless the organization
/// requires single sign-on.
async fn password_allowed(pool: &Pool, user: &User) -> Result<bool, ApiError> {
    Ok(user.break_glass || !org_settings::get(pool).await?.sso_only)
}

/// Finishes an SSO sign-in once its one-time handoff code has been redeemed.
pub async fn authenticate_sso(
    pool: &Pool,
    user_id: Uuid,
    client: &ClientInfo,
) -> Result<User, ApiError> {
    let user = users::get_by_id(pool, user_id)
        .await?
        .ok_or(ApiError::Unauthorized)?;
    if !user.is_active {
        audit_trail::record_failed_login(pool, Some(&user), &user.email, "deactivated", client)
            .await?;
        return Err(ApiError::Unauthorized);
    }
    audit_trail::record_login(pool, &user, "sso", client).await?;
    Ok(user)
}

/// `roles` is informational only (for a client deciding what to show):
/// every request re-loads the user, roles included, from the database (see
/// `AuthUser`), so a role change applies on the very next request without
/// waiting for the token to expire or the user to sign in again.
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    roles: Vec<Role>,
    exp: i64,
    iat: i64,
}

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    // Picks a random salt itself.
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h: PasswordHash| h.to_string())
        .map_err(|_| ApiError::Internal)
}

pub fn verify_password(password: &str, hash: &str) -> Result<bool, ApiError> {
    let parsed = PasswordHash::new(hash).map_err(|_| ApiError::Internal)?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

pub fn issue_access_token(
    config: &crate::config::AppConfig,
    user: &User,
) -> Result<String, ApiError> {
    let now = Utc::now();
    let claims = Claims {
        sub: user.id,
        roles: user.roles.granted().to_vec(),
        iat: now.timestamp(),
        exp: (now + ChronoDuration::from_std(config.access_token_ttl).unwrap()).timestamp(),
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(config.jwt_signing_secret.as_bytes()),
    )
    .map_err(|_| ApiError::Internal)
}

pub(crate) fn verify_access_token(
    config: &crate::config::AppConfig,
    token: &str,
) -> Result<Uuid, ApiError> {
    let data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(config.jwt_signing_secret.as_bytes()),
        &Validation::default(),
    )
    .map_err(|_| ApiError::Unauthorized)?;
    Ok(data.claims.sub)
}

fn sha256_hex(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Generates a new opaque refresh token, stores only its hash in `sessions`,
/// and returns the raw token to hand to the client -- the raw value never
/// touches the database or logs.
pub async fn create_session(
    pool: &Pool,
    config: &crate::config::AppConfig,
    user_id: Uuid,
    user_agent: Option<&str>,
    ip_address: Option<&str>,
) -> Result<String, ApiError> {
    let mut raw_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw_bytes);
    let raw_token = hex::encode(raw_bytes);
    let token_hash = sha256_hex(&raw_token);
    let expires_at: DateTime<Utc> =
        Utc::now() + ChronoDuration::from_std(config.refresh_token_ttl).unwrap();

    sqlx::query(
        "INSERT INTO sessions (id, user_id, refresh_token_hash, user_agent, ip_address, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(&token_hash)
    .bind(user_agent)
    .bind(ip_address)
    .bind(expires_at)
    .execute(pool)
    .await
    .map_err(servcat_db::DbError::from)?;

    Ok(raw_token)
}

/// How long an exchanged refresh token still works. A browser loading two
/// pages at once sends the same token with both, and only learns of the new
/// one when a response arrives, so this outlasts the 30 second request
/// timeout.
const ROTATION_GRACE_SECONDS: i64 = 60;

/// Exchanges a raw refresh token: returns whose it is, and starts its
/// `ROTATION_GRACE_SECONDS` if this is its first use. The caller must issue a
/// fresh one via `create_session` alongside a new access token (rotation
/// limits how long a leaked refresh token is any use).
pub async fn redeem_refresh_token(pool: &Pool, raw_token: &str) -> Result<Uuid, ApiError> {
    let token_hash = sha256_hex(raw_token);

    // Reusing it doesn't extend the grace period.
    sqlx::query(
        "UPDATE sessions SET rotated_at = CURRENT_TIMESTAMP \
         WHERE refresh_token_hash = ? AND rotated_at IS NULL",
    )
    .bind(&token_hash)
    .execute(pool)
    .await
    .map_err(servcat_db::DbError::from)?;

    sqlx::query_scalar(
        "SELECT user_id FROM sessions \
         WHERE refresh_token_hash = ? AND revoked_at IS NULL AND expires_at > CURRENT_TIMESTAMP \
           AND rotated_at > CURRENT_TIMESTAMP - INTERVAL ? SECOND",
    )
    .bind(&token_hash)
    .bind(ROTATION_GRACE_SECONDS)
    .fetch_optional(pool)
    .await
    .map_err(servcat_db::DbError::from)?
    .ok_or(ApiError::Unauthorized)
}

/// Signs out: the token stops working immediately, grace period or not.
pub async fn revoke_refresh_token(pool: &Pool, raw_token: &str) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP \
         WHERE refresh_token_hash = ? AND revoked_at IS NULL",
    )
    .bind(sha256_hex(raw_token))
    .execute(pool)
    .await
    .map_err(servcat_db::DbError::from)?;
    Ok(())
}

pub async fn revoke_all_sessions(pool: &Pool, user_id: Uuid) -> Result<(), ApiError> {
    sqlx::query("UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP WHERE user_id = ? AND revoked_at IS NULL")
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(servcat_db::DbError::from)?;
    Ok(())
}

/// Signs out everyone who may not use a password once single sign-on is
/// required. How a session was started isn't recorded, so that includes
/// people who used single sign-on all along.
pub async fn revoke_sessions_requiring_sso(pool: &Pool) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE sessions JOIN users ON users.id = sessions.user_id \
         SET sessions.revoked_at = CURRENT_TIMESTAMP \
         WHERE sessions.revoked_at IS NULL AND NOT users.break_glass",
    )
    .execute(pool)
    .await
    .map_err(servcat_db::DbError::from)?;
    Ok(())
}

const PASSWORD_RESET_TTL_MINUTES: i64 = 30;

/// Creates a single-use password reset token for `user_id`, valid for
/// `PASSWORD_RESET_TTL_MINUTES`, and returns the raw token -- only its
/// SHA-256 hash is stored (`password_resets.token_hash`), mirroring
/// `sessions.refresh_token_hash`; the raw value only ever exists in the
/// emailed reset link, never in the database or logs.
async fn create_password_reset_token(pool: &Pool, user_id: Uuid) -> Result<String, ApiError> {
    let mut raw_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw_bytes);
    let raw_token = hex::encode(raw_bytes);
    let token_hash = sha256_hex(&raw_token);
    let expires_at: DateTime<Utc> =
        Utc::now() + ChronoDuration::minutes(PASSWORD_RESET_TTL_MINUTES);

    sqlx::query(
        "INSERT INTO password_resets (id, user_id, token_hash, expires_at) VALUES (?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(&token_hash)
    .bind(expires_at)
    .execute(pool)
    .await
    .map_err(servcat_db::DbError::from)?;

    Ok(raw_token)
}

/// Best-effort: emails a password-reset link if (and only if) `email`
/// belongs to an active account with a local password set. Otherwise does
/// nothing and still returns `Ok(())` -- callers (the JSON API and the web
/// UI) must respond identically either way, so this endpoint can't be used
/// to enumerate which emails have accounts, whether they're SSO-only, or
/// whether they're deactivated.
pub async fn send_password_reset_email(
    pool: &Pool,
    mailer: &servcat_approvals::Mailer,
    email: &str,
    client: &ClientInfo,
) -> Result<(), ApiError> {
    let Some(user) = users::get_by_email(pool, email).await? else {
        return Ok(());
    };
    if !user.is_active || user.password_hash.is_none() || !password_allowed(pool, &user).await? {
        return Ok(());
    }

    let token = create_password_reset_token(pool, user.id).await?;
    audit_trail::record(
        pool,
        None,
        "auth.password_reset.request",
        Entity::new("user", user.id, &user.display_name),
        serde_json::json!({ "client": client }),
    )
    .await?;
    let link = format!(
        "{}/reset-password?token={token}",
        mailer
            .app_base_url()
            .unwrap_or_default()
            .trim_end_matches('/')
    );
    let body = format!(
        "A password reset was requested for your account.\n\n\
         If this was you, set a new password here (valid for {PASSWORD_RESET_TTL_MINUTES} minutes):\n\
         {link}\n\n\
         If you didn't request this, you can safely ignore this email -- your password hasn't \
         been changed.\n"
    );

    if let Err(err) = mailer
        .send_plain_text(&user.email, "Reset your password", body)
        .await
    {
        tracing::error!(error = %err, user_id = %user.id, "failed to send password reset email");
    }
    Ok(())
}

/// Validates a raw password-reset token (unused, unexpired), marks it used
/// (single-use, same rationale as refresh-token rotation), and returns the
/// user it belongs to. Maps a missing/expired/already-used token to
/// `BadRequest` rather than `Unauthorized` -- this is a public,
/// unauthenticated endpoint, so an invalid link is a bad-input problem, not
/// a missing-credential one.
async fn redeem_password_reset_token(pool: &Pool, raw_token: &str) -> Result<Uuid, ApiError> {
    let token_hash = sha256_hex(raw_token);

    let row: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, user_id FROM password_resets \
         WHERE token_hash = ? AND used_at IS NULL AND expires_at > CURRENT_TIMESTAMP",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await
    .map_err(servcat_db::DbError::from)?;

    let (reset_id, user_id) = row.ok_or_else(|| {
        ApiError::BadRequest("this password reset link is invalid or has expired".into())
    })?;

    sqlx::query("UPDATE password_resets SET used_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(reset_id)
        .execute(pool)
        .await
        .map_err(servcat_db::DbError::from)?;

    Ok(user_id)
}

/// Sets a new password from an emailed reset link, and signs out anyone
/// using the old, possibly compromised one. `BadRequest` means the link is
/// no good.
pub async fn reset_password(
    state: &AppState,
    raw_token: &str,
    new_password: &str,
    client: &ClientInfo,
) -> Result<(), ApiError> {
    let pool = &state.pool;
    let user_id = redeem_password_reset_token(pool, raw_token).await?;
    let user = users::get_by_id(pool, user_id)
        .await?
        .ok_or(ApiError::Internal)?;
    if !password_allowed(pool, &user).await? {
        return Err(ApiError::BadRequest(
            "this account signs in with Microsoft, not a password".into(),
        ));
    }
    let password_hash = hash_password(new_password)?;
    users::set_password_hash(pool, user_id, &password_hash).await?;
    revoke_all_sessions(pool, user_id).await?;
    login_limit::clear_account(state, user_id, client).await?;
    audit_trail::record(
        pool,
        Some(user.id),
        "auth.password_reset",
        Entity::new("user", user.id, &user.display_name),
        serde_json::json!({ "client": client }),
    )
    .await
}

/// Authenticated-user extractor: validates the bearer JWT's signature and
/// expiry, then re-checks `is_active` against the database on every request
/// so a deactivated account's still-unexpired access token stops working
/// immediately rather than waiting out its (short) TTL.
pub struct AuthUser(pub User);

impl AuthUser {
    /// Passes if the user holds *any* of `allowed` (permissions are the
    /// union of every role they hold).
    pub fn require_role(&self, allowed: &[Role]) -> Result<(), ApiError> {
        if self.0.has_any_role(allowed) {
            Ok(())
        } else {
            Err(ApiError::Forbidden)
        }
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let TypedHeader(Authorization(bearer)) = parts
            .extract::<TypedHeader<Authorization<Bearer>>>()
            .await
            .map_err(|_| ApiError::Unauthorized)?;

        let user_id = verify_access_token(&state.config, bearer.token())?;

        let user = users::get_by_id(&state.pool, user_id)
            .await
            .map_err(ApiError::from)?
            .filter(|u| u.is_active)
            .ok_or(ApiError::Unauthorized)?;

        Ok(AuthUser(user))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made by argon2 0.5. If this fails, nobody's password works any more.
    const STORED: &str = "$argon2id$v=19$m=19456,t=2,p=1$aMxWddikqr9+4M6LfsKnyg$5OfvvTIHFRbCNdeVKVXNAKnl1+wDDQzv/kBtgFIttS4";

    #[test]
    fn stored_passwords_still_work() {
        assert!(verify_password("correct horse battery", STORED).unwrap());
        assert!(!verify_password("correct horse batterY", STORED).unwrap());
        assert!(verify_password("x", "not a hash").is_err());
    }

    #[test]
    fn new_passwords_are_stored_the_same_way() {
        let (one, two) = (
            hash_password("pässword").unwrap(),
            hash_password("pässword").unwrap(),
        );
        assert_ne!(one, two, "each has its own salt");
        assert!(verify_password("pässword", &one).unwrap());
        // Algorithm, version and cost; then the salt's and hash's lengths.
        let parts = |hash: &str| -> (String, usize, usize) {
            let p: Vec<&str> = hash.split('$').collect();
            (p[..4].join("$"), p[4].len(), p[5].len())
        };
        assert_eq!(parts(&one), parts(STORED));
        assert_eq!(parts(&one).0, "$argon2id$v=19$m=19456,t=2,p=1");
    }

    /// Sessions and reset links are looked up by this.
    #[test]
    fn stored_tokens_are_still_found() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
