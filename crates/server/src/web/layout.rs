//! The header/nav chrome every page template shares. Every leaf template
//! embeds a `Layout` field and `base.html` reads through it (`{{
//! layout.app_name }}` etc.) -- Askama has no separate "master page data"
//! concept, so composition is how every page gets the org name/logo and
//! current user without repeating itself.

use servcat_db::repositories::org_settings;
use servcat_model::User;

use crate::{error::ApiError, state::AppState};

pub struct Layout {
    pub app_name: String,
    pub logo_url: Option<String>,
    pub user_display_name: String,
    pub user_role_label: String,
    pub is_admin: bool,
    pub is_staff: bool,
    /// Approvals this user may decide right now (their own, plus any they
    /// cover as an active delegate) -- the nav badge.
    pub pending_approvals: i64,
    /// Tickets given up on, shown to admins in the admin menu.
    pub failed_tickets: i64,
    /// The account the server was installed with, while it still has that
    /// password. Admins only, as is `audit_problem`.
    pub setup_account: Option<String>,
    pub audit_problem: bool,
    pub can_reset_password: bool,
    pub active_nav: &'static str,
    /// The org's admin-configured display timezone (IANA name, e.g.
    /// `"America/Chicago"`) -- see `crate::timezone`. Templates should
    /// prefer `format_local` over reading this field directly.
    pub timezone: String,
}

impl Layout {
    pub async fn load(
        state: &AppState,
        user: &User,
        active_nav: &'static str,
    ) -> Result<Self, ApiError> {
        let settings = org_settings::get(&state.pool).await?;
        let pending_approvals =
            servcat_db::repositories::approvals::count_pending_for_approver(&state.pool, user.id)
                .await?;
        let failed_tickets = if user.is_admin() {
            servcat_db::repositories::tickets::count_failed(&state.pool).await?
        } else {
            0
        };
        let setup_account = if user.is_admin() {
            servcat_db::repositories::users::setup_account(&state.pool).await?
        } else {
            None
        };
        Ok(Self {
            app_name: settings.app_name,
            logo_url: settings.logo_url,
            user_display_name: user.display_name.clone(),
            user_role_label: user.roles.labels(),
            is_admin: user.is_admin(),
            is_staff: user.is_staff(),
            pending_approvals,
            failed_tickets,
            setup_account,
            audit_problem: user.is_admin() && state.audit_watch.lock().unwrap().problem_found,
            can_reset_password: state.mailer.is_some(),
            active_nav,
            timezone: settings.timezone,
        })
    }

    /// Renders a stored UTC timestamp in the org's configured timezone --
    /// used from templates as `{{ layout.format_local(some_timestamp) }}`.
    /// Takes `dt` by reference because Askama passes call arguments by
    /// reference regardless of the field's actual type (see
    /// `is_selected_parent` in `admin/departments.rs` for the same gotcha).
    pub fn format_local(&self, dt: &chrono::DateTime<chrono::Utc>) -> String {
        crate::timezone::format_local(dt, &self.timezone)
    }
}
