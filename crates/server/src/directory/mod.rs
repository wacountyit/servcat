//! Keeping people's departments, managers and accounts matching Microsoft
//! Entra ID, and their roles matching its groups. An admin looks over the
//! first sync before anything changes; after that it runs by itself.

mod graph;
pub mod plan;

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use servcat_approvals::RequestUpdateNotification;
use servcat_db::{
    Pool, lock,
    repositories::{departments, directory, org_settings, users},
};
use servcat_model::{
    DirectoryDepartmentMapping, DirectoryRoleMapping, DirectorySyncRun, NewDepartment, NewUser,
    Role, SyncStatus, User,
};
use uuid::Uuid;

use self::{
    graph::{GraphClient, GraphError},
    plan::{Inputs, NewAccount, Plan},
};
use crate::{
    admin_ops,
    audit_trail::{self, Entity},
    config::AzureSsoConfig,
    error::ApiError,
    sso::Memberships,
    state::AppState,
    user_admin,
};

/// Someone disabled in Entra ID is out of ServCat within this long.
pub const SYNC_EVERY: chrono::Duration = chrono::Duration::hours(6);
const RETRY_AFTER_FAILURE: chrono::Duration = chrono::Duration::hours(1);
/// A sign-in doesn't wait longer than this to find out someone's department.
const SIGN_IN_PATIENCE: Duration = Duration::from_secs(8);
/// More linked accounts than this missing at once means it's the wrong
/// directory, not that they've all left.
const MAX_MISSING: usize = 100;

pub struct Directory {
    graph: GraphClient,
}

impl Directory {
    pub fn new(config: AzureSsoConfig) -> Self {
        Directory {
            graph: GraphClient::new(config),
        }
    }
}

/// One sync at a time, whichever copy of the server runs it.
const LOCK: &str = "directory-sync";
/// How long an admin's sync waits for one already running.
const LOCK_WAIT_SECONDS: u32 = 300;

fn busy() -> ApiError {
    ApiError::Conflict("a directory sync is already running; try again in a few minutes".into())
}

/// What an admin was last shown, and may now apply.
async fn preview(pool: &Pool) -> Result<Option<Plan>, ApiError> {
    Ok(directory::preview(pool)
        .await?
        .and_then(|plan| serde_json::from_str(&plan).ok()))
}

async fn set_preview(pool: &Pool, plan: Option<&Plan>) -> Result<(), ApiError> {
    let plan = plan
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| ApiError::Internal)?;
    directory::set_preview(pool, plan.as_deref()).await?;
    Ok(())
}

fn configured(state: &AppState) -> Result<Arc<Directory>, ApiError> {
    state.directory.clone().ok_or_else(|| {
        ApiError::BadRequest("set up Microsoft sign-in first; directory sync uses it too".into())
    })
}

const ENTITY: Entity<'static> = Entity {
    kind: "directory",
    id: None,
    name: "Microsoft directory",
};

#[derive(Debug, thiserror::Error)]
enum SyncError {
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Api(#[from] ApiError),
}

impl From<servcat_db::DbError> for SyncError {
    fn from(err: servcat_db::DbError) -> Self {
        SyncError::Api(err.into())
    }
}

impl From<SyncError> for ApiError {
    fn from(err: SyncError) -> Self {
        match err {
            SyncError::Graph(err) => ApiError::BadRequest(err.message),
            SyncError::Api(err) => err,
        }
    }
}

async fn work_out(state: &AppState, directory: &Directory) -> Result<Plan, SyncError> {
    let found = directory.graph.everyone().await?;
    if found.people.is_empty() {
        return Err(GraphError::new("Microsoft Graph listed no users at all").into());
    }
    let users = users::list(&state.pool, true).await?;
    // The list can lag behind new accounts, so make sure before calling
    // anyone gone.
    let missing = plan::missing(&found.people, &users);
    if missing.len() > MAX_MISSING {
        return Err(GraphError::new(format!(
            "{} ServCat accounts aren't in this Entra ID directory. Check AZURE_TENANT_ID",
            missing.len()
        ))
        .into());
    }
    let (mut gone, mut late) = (HashSet::new(), Vec::new());
    for user in missing {
        let id = user.external_idp_subject.as_deref().unwrap_or_default();
        match directory.graph.person(id).await? {
            Some(person) => late.push(person),
            None => {
                gone.insert(user.id);
            }
        }
    }
    let people = [found.people, late].concat();
    Ok(plan::plan(
        &Inputs {
            people: &people,
            managers_read: found.managers_read,
            users: &users,
            departments: &departments::list(&state.pool).await?,
            mappings: &directory::department_mappings(&state.pool).await?,
            gone: &gone,
        },
        None,
    ))
}

/// Carries on if the caller goes away, so a slow answer from Microsoft or an
/// impatient browser can't stop a sync halfway.
async fn detached<T: Send + 'static>(
    work: impl Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::spawn(work).await.map_err(|err| {
        tracing::error!(error = %err, "directory sync stopped unexpectedly");
        ApiError::Internal
    })?
}

/// Works out what a sync would change, for an admin to look over.
pub async fn check(state: &AppState) -> Result<Plan, ApiError> {
    let directory = configured(state)?;
    let state = state.clone();
    detached(async move {
        let work = async {
            set_preview(&state.pool, None).await?;
            let plan = work_out(&state, &directory).await?;
            set_preview(&state.pool, Some(&plan)).await?;
            Ok(plan)
        };
        lock::with(&state.pool, LOCK, LOCK_WAIT_SECONDS, work)
            .await?
            .unwrap_or_else(|| Err(busy()))
    })
    .await
}

/// Makes the changes an admin has looked over, and from then on keeps
/// syncing. Refuses if they're no longer the changes there'd be.
pub async fn apply_checked(state: &AppState, actor: &User) -> Result<Plan, ApiError> {
    let directory = configured(state)?;
    let (state, actor) = (state.clone(), actor.clone());
    detached(async move {
        let work = async {
            let Some(seen) = preview(&state.pool).await? else {
                return Err(ApiError::Conflict(
                    "check what would change first, then apply it".into(),
                ));
            };
            let plan = work_out(&state, &directory).await?;
            if !plan.same_changes(&seen) {
                set_preview(&state.pool, Some(&plan)).await?;
                return Err(ApiError::Conflict(
                    "something changed since you checked, so nothing was applied -- look over the \
                 new list and apply that"
                        .into(),
                ));
            }
            set_preview(&state.pool, None).await?;
            let result = apply(&state, &plan, Some(&actor)).await;
            record_run(&state.pool, Some(&actor), &plan, &result).await?;
            result?;
            set_enabled(&state.pool, &actor, true).await?;
            Ok(plan)
        };
        lock::with(&state.pool, LOCK, LOCK_WAIT_SECONDS, work)
            .await?
            .unwrap_or_else(|| Err(busy()))
    })
    .await
}

async fn record_run(
    pool: &Pool,
    actor: Option<&User>,
    plan: &Plan,
    result: &Result<(), ApiError>,
) -> Result<(), ApiError> {
    let (status, error) = match result {
        Ok(()) => (SyncStatus::Applied, None),
        Err(err) => (
            SyncStatus::Failed,
            Some(format!("stopped partway through making changes: {err}")),
        ),
    };
    let plan = serde_json::to_string(plan).map_err(|_| ApiError::Internal)?;
    let actor = actor.map(|a| a.id);
    directory::record_run(pool, actor, status, error.as_deref(), Some(&plan)).await?;
    Ok(())
}

pub async fn turn_off(state: &AppState, actor: &User) -> Result<(), ApiError> {
    set_preview(&state.pool, None).await?;
    set_enabled(&state.pool, actor, false).await
}

async fn set_enabled(pool: &Pool, actor: &User, enabled: bool) -> Result<(), ApiError> {
    let before = org_settings::get(pool).await?;
    directory::set_enabled(pool, enabled).await?;
    let after = org_settings::get(pool).await?;
    admin_ops::settings_changed(pool, actor, "settings.update", &before, &after).await
}

async fn create_account(pool: &Pool, new: &NewAccount) -> Result<User, ApiError> {
    let created = users::create(
        pool,
        &NewUser {
            email: new.email.clone(),
            display_name: new.name.clone(),
            password: None,
            external_idp_subject: Some(new.directory_id.clone()),
            department_id: None,
            manager_user_id: None,
            roles: vec![],
            role: None,
        },
        None,
    )
    .await?;
    Ok(created)
}

/// Safe to repeat: whatever an interrupted run didn't get to, the next will.
async fn apply(state: &AppState, plan: &Plan, actor: Option<&User>) -> Result<(), ApiError> {
    let pool = &state.pool;
    let actor = actor.map(|a| a.id);

    let mut created: HashMap<&str, Uuid> = HashMap::new();
    for new in &plan.create {
        let user = create_account(pool, new).await?;
        audit_trail::record(
            pool,
            actor,
            "directory.user.create",
            Entity::new("user", user.id, &user.display_name),
            json!({ "email": user.email, "reason": "is someone's manager" }),
        )
        .await?;
        created.insert(&new.directory_id, user.id);
    }
    for back in &plan.reactivate {
        users::set_active_from_directory(pool, back.user_id, true).await?;
        audit_trail::record(
            pool,
            actor,
            "directory.user.reactivate",
            Entity::new("user", back.user_id, &back.name),
            json!({ "reason": "enabled in Entra ID again" }),
        )
        .await?;
    }
    for update in &plan.update {
        let id = update
            .user_id
            .or_else(|| created.get(update.directory_id.as_str()).copied());
        let Some(before) = users::get_by_id(pool, id.unwrap_or_default()).await? else {
            continue;
        };
        let manager = update.manager.as_ref().and_then(|m| {
            m.user_id
                .or_else(|| created.get(m.directory_id.as_str()).copied())
        });
        let job_title = match &update.job_title {
            Some(change) => change.to.as_deref(),
            None => before.job_title.as_deref(),
        };
        let department = update.department.as_ref().map(|d| d.department_id);
        users::set_directory_details(pool, before.id, department, manager, job_title).await?;
        if let Some(after) = users::get_by_id(pool, before.id).await? {
            let entity = Entity::new("user", after.id, &after.display_name);
            let action = "directory.user.update";
            audit_trail::record_change(pool, actor, action, entity, &before, &after).await?;
        }
    }
    for leaver in &plan.deactivate {
        users::set_active_from_directory(pool, leaver.user_id, false).await?;
        crate::auth::revoke_all_sessions(pool, leaver.user_id).await?;
        audit_trail::record(
            pool,
            actor,
            "directory.user.deactivate",
            Entity::new("user", leaver.user_id, &leaver.name),
            json!({ "reason": leaver.reason.label() }),
        )
        .await?;
    }
    if plan.changes() > 0 {
        tracing::info!(
            created = plan.create.len(),
            updated = plan.update.len(),
            deactivated = plan.deactivate.len(),
            reactivated = plan.reactivate.len(),
            "directory sync made changes"
        );
    }
    Ok(())
}

pub fn spawn(state: AppState, check_every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(check_every);
        loop {
            ticker.tick().await;
            if let Err(err) = run_if_due(&state).await {
                tracing::error!(error = %err, "directory sync failed");
            }
        }
    })
}

/// Runs a sync if it's on and one is due. Returns whether it did.
pub async fn run_if_due(state: &AppState) -> Result<bool, ApiError> {
    let Some(directory) = &state.directory else {
        return Ok(false);
    };
    if !org_settings::get(&state.pool).await?.directory_sync {
        return Ok(false);
    }
    // Whoever has the lock is doing it already.
    let ran = lock::with(&state.pool, LOCK, 0, sync_if_due(state, directory)).await?;
    ran.unwrap_or(Ok(false))
}

async fn sync_if_due(state: &AppState, directory: &Directory) -> Result<bool, ApiError> {
    let last = directory::last_run(&state.pool).await?;
    if let Some(last) = &last {
        let wait = match last.status {
            SyncStatus::Failed => RETRY_AFTER_FAILURE,
            _ => SYNC_EVERY,
        };
        if Utc::now() - last.finished_at < wait {
            return Ok(false);
        }
    }

    let (status, problem) = match work_out(state, directory).await {
        Ok(plan) if plan.deactivates_too_many() => {
            let problem = format!(
                "It would deactivate {} of the {} people it knows, which looks like a mistake, \
                 so nothing was changed",
                plan.deactivate.len(),
                plan.matched
            );
            let json = serde_json::to_string(&plan).map_err(|_| ApiError::Internal)?;
            let held = SyncStatus::Held;
            directory::record_run(&state.pool, None, held, Some(&problem), Some(&json)).await?;
            (held, Some(problem))
        }
        Ok(plan) => {
            let result = apply(state, &plan, None).await;
            record_run(&state.pool, None, &plan, &result).await?;
            match result {
                Ok(()) => (SyncStatus::Applied, None),
                Err(err) => (SyncStatus::Failed, Some(err.to_string())),
            }
        }
        Err(err) => {
            let problem = err.to_string();
            let failed = SyncStatus::Failed;
            directory::record_run(&state.pool, None, failed, Some(&problem), None).await?;
            (failed, Some(problem))
        }
    };
    if let Some(problem) = problem {
        tracing::error!(problem, "directory sync needs attention");
        // Once, not on every try until it's fixed.
        if last.is_none_or(|l| l.status != status) {
            tell_admins(state, &problem).await?;
        }
    }
    Ok(true)
}

async fn tell_admins(state: &AppState, problem: &str) -> Result<(), ApiError> {
    for admin in users::list(&state.pool, false).await? {
        if admin.is_admin() {
            state
                .notifier
                .notify_request_update(&RequestUpdateNotification {
                    recipient: &admin,
                    subject: "ServCat: directory sync needs attention".into(),
                    body: format!(
                        "ServCat couldn't sync people from Microsoft Entra ID.\n\n{problem}.\n\n\
                         Until it's sorted out, new departments and managers aren't picked up, \
                         and leavers aren't deactivated.\n"
                    ),
                    path: "/admin/directory".into(),
                })
                .await;
        }
    }
    Ok(())
}

/// Gets someone's department and manager as they sign in for the first time,
/// rather than at the next sync. Signing in works regardless.
pub async fn welcome(state: &AppState, user: &User) {
    if let Err(err) = try_welcome(state, user).await {
        tracing::warn!(error = %err, user_id = %user.id, "couldn't look up a new user in Entra ID; the next sync will");
    }
}

async fn try_welcome(state: &AppState, user: &User) -> Result<(), SyncError> {
    let (Some(directory), Some(id)) = (&state.directory, &user.external_idp_subject) else {
        return Ok(());
    };
    if !org_settings::get(&state.pool).await?.directory_sync {
        return Ok(());
    }
    let look_up = async {
        let mut people = Vec::from_iter(directory.graph.person(id).await?);
        if let Some(manager) = people.first().and_then(|p| p.manager_id.clone()) {
            people.extend(directory.graph.person(&manager).await?);
        }
        Ok::<_, GraphError>(people)
    };
    let people = tokio::time::timeout(SIGN_IN_PATIENCE, look_up)
        .await
        .map_err(|_| GraphError::new("Microsoft Graph took too long"))??;
    // A sync already under way may be about to do the same; let the next one.
    let welcome = async {
        let plan = plan::plan(
            &Inputs {
                people: &people,
                managers_read: true,
                users: &users::list(&state.pool, true).await?,
                departments: &departments::list(&state.pool).await?,
                mappings: &directory::department_mappings(&state.pool).await?,
                gone: &HashSet::new(),
            },
            Some(user.id),
        );
        apply(state, &plan, None).await
    };
    match lock::with(&state.pool, LOCK, 0, welcome).await? {
        Some(result) => Ok(result?),
        None => Err(GraphError::new("a sync is already running").into()),
    }
}

/// Grants the roles mapped to someone's groups and app roles, and takes away
/// those that no longer are. Runs at every SSO sign-in.
pub async fn apply_roles(
    pool: &Pool,
    user: &User,
    memberships: &Memberships,
) -> Result<(), ApiError> {
    let mappings = directory::role_mappings(pool).await?;
    let entitled: Vec<Role> = mappings
        .iter()
        .filter(|m| {
            memberships
                .values
                .iter()
                .any(|v| v.eq_ignore_ascii_case(&m.claim_value))
        })
        .map(|m| m.role_id)
        .collect();
    let entity = Entity::new("user", user.id, &user.display_name);
    let mut revoke = Vec::new();
    if memberships.groups_omitted {
        if !mappings.is_empty() {
            tracing::warn!(user_id = %user.id, "in too many groups for Entra ID to list; roles from groups not updated");
            let reason = "in too many groups for Microsoft to list; no roles were taken away";
            let action = "directory.role.incomplete";
            audit_trail::record(pool, None, action, entity, json!({ "reason": reason })).await?;
        }
    } else {
        for role in user.directory_roles.granted() {
            if entitled.contains(role) {
                continue;
            }
            match user_admin::ensure_can_revoke(pool, user, *role).await {
                Ok(()) => revoke.push(*role),
                Err(ApiError::Conflict(reason)) => {
                    tracing::warn!(user_id = %user.id, %role, %reason, "kept a role Entra ID no longer gives");
                }
                Err(err) => return Err(err),
            }
        }
    }
    let (granted, revoked) = users::sync_directory_roles(pool, user.id, &entitled, &revoke).await?;
    for (action, roles) in [("user.role.grant", granted), ("user.role.revoke", revoked)] {
        for role in roles {
            let metadata = json!({ "role": role, "source": "Microsoft sign-in" });
            audit_trail::record(pool, None, action, entity, metadata).await?;
        }
    }
    Ok(())
}

pub async fn set_role_mappings(
    pool: &Pool,
    actor: &User,
    mappings: &[DirectoryRoleMapping],
) -> Result<Vec<DirectoryRoleMapping>, ApiError> {
    let mut clean: Vec<DirectoryRoleMapping> = Vec::new();
    for mapping in mappings {
        let claim_value = mapping.claim_value.trim().to_string();
        let description = mapping.description.as_deref().map(str::trim);
        if claim_value.is_empty() || claim_value.chars().count() > 255 {
            return Err(ApiError::BadRequest(
                "enter a group's object ID or an app role's value".into(),
            ));
        }
        if description.is_some_and(|d| d.chars().count() > 255) {
            return Err(ApiError::BadRequest("that description is too long".into()));
        }
        if mapping.role_id == Role::Requester {
            return Err(ApiError::BadRequest(
                "everyone is a requester already".into(),
            ));
        }
        if clean.iter().any(|m| {
            m.role_id == mapping.role_id
                && m.claim_value.to_lowercase() == claim_value.to_lowercase()
        }) {
            return Err(ApiError::Conflict(format!(
                "{claim_value} already gives the {} role",
                mapping.role_id.label()
            )));
        }
        clean.push(DirectoryRoleMapping {
            claim_value,
            role_id: mapping.role_id,
            description: description.filter(|d| !d.is_empty()).map(str::to_string),
        });
    }
    let describe = |mappings: &[DirectoryRoleMapping]| {
        let list: Vec<String> = mappings
            .iter()
            .map(|m| format!("{} \u{2192} {}", m.claim_value, m.role_id))
            .collect();
        json!({ "role_mappings": list.join(", ") })
    };
    let before = directory::role_mappings(pool).await?;
    directory::set_role_mappings(pool, &clean).await?;
    let after = directory::role_mappings(pool).await?;
    let action = "directory.role_mappings.update";
    let (from, to) = (describe(&before), describe(&after));
    audit_trail::record_change(pool, actor.id, action, ENTITY, &from, &to).await?;
    Ok(after)
}

/// Where people in one of Entra ID's departments go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepartmentTarget {
    /// The ServCat department with the same name, if there is one.
    SameName,
    /// Nowhere, on purpose.
    Nowhere,
    /// A new ServCat department with that name.
    Create,
    Department(Uuid),
}

impl std::str::FromStr for DepartmentTarget {
    type Err = ApiError;

    fn from_str(value: &str) -> Result<Self, ApiError> {
        Ok(match value {
            "same_name" => DepartmentTarget::SameName,
            "none" => DepartmentTarget::Nowhere,
            "create" => DepartmentTarget::Create,
            id => DepartmentTarget::Department(id.parse().map_err(|_| {
                ApiError::BadRequest(format!(
                    "'{id}' is not same_name, none, create or a department id"
                ))
            })?),
        })
    }
}

pub async fn set_department(
    state: &AppState,
    actor: &User,
    directory_name: &str,
    target: DepartmentTarget,
) -> Result<(), ApiError> {
    let pool = &state.pool;
    let name = directory_name.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(ApiError::BadRequest("name a department in Entra ID".into()));
    }
    let before = directory::department_mappings(pool).await?;
    let current = before
        .iter()
        .find(|m| m.directory_name.to_lowercase() == name.to_lowercase());
    let department_id = match target {
        DepartmentTarget::SameName | DepartmentTarget::Create => {
            if target == DepartmentTarget::Create
                && departments::get_by_name(pool, name).await?.is_none()
            {
                let new = NewDepartment {
                    name: name.into(),
                    parent_department_id: None,
                };
                admin_ops::create_department(pool, actor, &new).await?;
            }
            if current.is_some() {
                directory::clear_department_mapping(pool, name).await?;
            }
            None
        }
        DepartmentTarget::Nowhere => Some(None),
        DepartmentTarget::Department(id) => Some(Some(admin_ops::department(pool, id).await?.id)),
    };
    if let Some(department_id) = department_id {
        let mapping = DirectoryDepartmentMapping {
            directory_name: name.into(),
            department_id,
        };
        directory::set_department_mapping(pool, &mapping).await?;
    }
    // What was checked no longer reflects this.
    set_preview(&state.pool, None).await?;
    let describe = |mapping: Option<Option<Uuid>>| match mapping {
        None => json!({ "department": "same name" }),
        Some(None) => json!({ "department": "none" }),
        Some(Some(id)) => json!({ "department": id }),
    };
    let entity = Entity { name, ..ENTITY };
    audit_trail::record_change(
        pool,
        actor.id,
        "directory.department_mapping.update",
        entity,
        &describe(current.map(|m| m.department_id)),
        &describe(department_id),
    )
    .await
}

/// The latest sync, for the admin pages and API.
#[derive(Debug, Clone, Serialize)]
pub struct Run {
    pub status: SyncStatus,
    pub error: Option<String>,
    pub automatic: bool,
    pub finished_at: servcat_model::Timestamp,
    pub plan: Option<Plan>,
}

impl From<DirectorySyncRun> for Run {
    fn from(run: DirectorySyncRun) -> Self {
        Run {
            status: run.status,
            error: run.error,
            automatic: run.started_by.is_none(),
            finished_at: run.finished_at,
            plan: run.plan_json.and_then(|p| serde_json::from_str(&p).ok()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Status {
    /// Microsoft sign-in is set up, which this needs.
    pub available: bool,
    pub enabled: bool,
    pub last_run: Option<Run>,
    /// What an admin checked but hasn't applied.
    pub preview: Option<Plan>,
    /// Entra ID's department names, as of the latest look at it.
    pub directory_departments: std::collections::BTreeMap<String, usize>,
    pub department_mappings: Vec<DirectoryDepartmentMapping>,
    pub role_mappings: Vec<DirectoryRoleMapping>,
}

pub async fn status(state: &AppState) -> Result<Status, ApiError> {
    let pool = &state.pool;
    let preview = preview(pool).await?;
    let known = match &preview {
        Some(plan) => Some(plan.departments.clone()),
        None => directory::last_run_with_plan(pool)
            .await?
            .and_then(|run| Some(Run::from(run).plan?.departments)),
    };
    Ok(Status {
        available: state.directory.is_some(),
        enabled: org_settings::get(pool).await?.directory_sync,
        last_run: directory::last_run(pool).await?.map(Run::from),
        preview,
        directory_departments: known.unwrap_or_default(),
        department_mappings: directory::department_mappings(pool).await?,
        role_mappings: directory::role_mappings(pool).await?,
    })
}
