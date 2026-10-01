use askama::Template;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde_json::json;
use servcat_db::repositories::{catalog, checklists, workflow_definitions};
use servcat_model::{
    CatalogItemDetails, ChecklistBypass, ChecklistWithItems, InputType, SelfHelpAttestation,
    ServiceCatalogItem, Step, StepKind, User, WorkflowGraph,
};
use uuid::Uuid;

use crate::{
    error::ApiError,
    orchestrator, self_help,
    state::AppState,
    web::{
        layout::Layout,
        markdown,
        render::{WebError, html},
        session::WebUser,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/catalog", get(show))
        .route("/catalog/{id}", get(item_detail))
        .route("/catalog/{id}/request", post(start_request))
        .route("/catalog/{id}/checklist", post(save_checklist_progress))
}

/// Section order for the catalog's category groupings -- matches the
/// starter catalog's own category list (see `catalog_seed`) so the page
/// reads the same way it was designed, but this is just a display order:
/// any category an admin types in by hand that isn't on this list still
/// gets its own section, sorted alphabetically after these.
const CATEGORY_ORDER: &[&str] = &[
    "Accounts & Access",
    "Network & Connectivity",
    "Workstations & Devices",
    "Software",
    "Printing, Copying & Scanning",
    "Telephone & Mobile",
    "Audio/Visual & Collaboration",
    "Servers, Data & Infrastructure",
    "Security & Physical Access",
    "Other",
];

struct CatalogCard {
    item: ServiceCatalogItem,
    /// Lowercased "name summary keywords...", searched client-side against
    /// the lowercased contents of the search box -- see
    /// `static/catalog_search.js`.
    search_blob: String,
}

struct CategoryGroup {
    name: String,
    cards: Vec<CatalogCard>,
}

#[derive(Template)]
#[template(path = "catalog.html")]
struct CatalogTemplate {
    layout: Layout,
    groups: Vec<CategoryGroup>,
    categories: Vec<String>,
    has_items: bool,
}

fn build_groups(items: Vec<ServiceCatalogItem>) -> (Vec<CategoryGroup>, Vec<String>) {
    let mut by_category: std::collections::HashMap<String, Vec<CatalogCard>> =
        std::collections::HashMap::new();
    for item in items {
        let details = item.details();
        let search_blob = format!(
            "{} {} {}",
            item.name.to_lowercase(),
            item.summary.clone().unwrap_or_default().to_lowercase(),
            details.keywords.join(" ").to_lowercase()
        );
        let category = item.category.clone().unwrap_or_else(|| "Other".to_string());
        by_category
            .entry(category)
            .or_default()
            .push(CatalogCard { item, search_blob });
    }
    for cards in by_category.values_mut() {
        cards.sort_by(|a, b| {
            a.item
                .sort_order
                .cmp(&b.item.sort_order)
                .then_with(|| a.item.name.cmp(&b.item.name))
        });
    }

    let mut names: Vec<String> = CATEGORY_ORDER
        .iter()
        .map(|s| s.to_string())
        .filter(|c| by_category.contains_key(c))
        .collect();
    let mut leftover: Vec<String> = by_category
        .keys()
        .filter(|c| !CATEGORY_ORDER.contains(&c.as_str()))
        .cloned()
        .collect();
    leftover.sort();
    names.extend(leftover);

    let groups = names
        .iter()
        .map(|name| CategoryGroup {
            name: name.clone(),
            cards: by_category.remove(name).unwrap_or_default(),
        })
        .collect();
    (groups, names)
}

async fn show(State(state): State<AppState>, WebUser(user): WebUser) -> Result<Response, WebError> {
    let layout = Layout::load(&state, &user, "catalog").await?;
    let mut items = catalog::list(&state.pool, false).await?;
    let chains = servcat_db::repositories::approval_chains::all_service_steps(&state.pool).await?;
    for item in &mut items {
        apply_chain_label(item, chains.get(&item.id).map(Vec::as_slice));
    }
    let has_items = !items.is_empty();
    let (groups, categories) = build_groups(items);
    Ok(html(CatalogTemplate {
        layout,
        groups,
        categories,
        has_items,
    }))
}

struct QuestionPreview {
    label: String,
    /// Whether to add an "(optional)" hint: not required, and the label
    /// doesn't already say so (many starter-catalog labels do).
    show_optional: bool,
    /// Only asked depending on an earlier answer (a `show_if` field).
    conditional: bool,
}

/// Walks the leading run of `Question`/`Group` steps starting at the
/// workflow's entry step, stopping at the first other step -- just enough
/// to show a requester what they'll be asked before they click "Request",
/// without re-implementing the engine's own branching/approval logic here.
fn preview_questions(graph: &WorkflowGraph) -> Vec<QuestionPreview> {
    let mut questions = Vec::new();
    let mut current: Option<&Step> = graph.step(&graph.entry_step_id);
    let mut visited = 0;
    while let Some(step) = current
        && visited < graph.steps.len()
    {
        visited += 1;
        match &step.kind {
            StepKind::Question { required, next, .. } => {
                questions.push(QuestionPreview {
                    show_optional: !*required && !mentions_optional(&step.label),
                    label: step.label.clone(),
                    conditional: false,
                });
                current = graph.step(next);
            }
            StepKind::Group { fields, next } => {
                questions.extend(fields.iter().map(|f| QuestionPreview {
                    label: f.label.clone(),
                    show_optional: !f.required
                        && f.input_type != InputType::Checkbox
                        && !mentions_optional(&f.label),
                    conditional: f.show_if.is_some(),
                }));
                current = graph.step(next);
            }
            _ => break,
        }
    }
    questions
}

pub fn mentions_optional(label: &str) -> bool {
    label.to_lowercase().contains("(optional")
}

struct ChecklistItemView {
    id: Uuid,
    label: String,
    help_html: Option<String>,
    required: bool,
    checked: bool,
}

/// The "Before you submit a request" panel. Rendered with the requester's
/// saved (or just-submitted) checks already applied, so the page is fully
/// usable without JS: the Request button is only enabled server-side once
/// every required step is checked, and "Save my progress" is the no-JS way
/// to get there. `static/self_help.js` just does the same live.
struct SelfHelpPanel {
    version: i32,
    intro: String,
    items: Vec<ChecklistItemView>,
    bypasses: Vec<ChecklistBypass>,
    required_total: usize,
    required_done: usize,
    complete: bool,
    error: Option<String>,
}

const DEFAULT_INTRO: &str =
    "Most of these issues are resolved by the steps below. Please try each one.";

fn build_panel(
    checklist: &ChecklistWithItems,
    checked: &[Uuid],
    error: Option<String>,
) -> SelfHelpPanel {
    let items: Vec<ChecklistItemView> = checklist
        .items
        .iter()
        .map(|item| ChecklistItemView {
            id: item.id,
            label: item.label.clone(),
            help_html: item
                .help_text
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .map(markdown::to_html),
            required: item.required,
            checked: checked.contains(&item.id),
        })
        .collect();
    let required_total = items.iter().filter(|i| i.required).count();
    let required_done = items.iter().filter(|i| i.required && i.checked).count();
    SelfHelpPanel {
        version: checklist.checklist.version,
        intro: checklist
            .checklist
            .intro_text
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_INTRO.to_string()),
        items,
        bypasses: checklist.bypasses.clone(),
        required_total,
        required_done,
        complete: required_done == required_total,
        error,
    }
}

#[derive(Template)]
#[template(path = "catalog_item.html")]
struct CatalogItemTemplate {
    layout: Layout,
    item: ServiceCatalogItem,
    details: CatalogItemDetails,
    questions: Vec<QuestionPreview>,
    self_help: Option<SelfHelpPanel>,
}

/// Shows the label generated from the service's approval chain, so the
/// catalog can never drift from what actually happens; a service without a
/// chain keeps its stored label (its workflow may have its own approvals).
fn apply_chain_label(
    item: &mut ServiceCatalogItem,
    chain: Option<&[servcat_model::ApprovalStepSpec]>,
) {
    if let Some(steps) = chain.filter(|s| !s.is_empty()) {
        item.approval_label = Some(servcat_model::chain_label(steps));
    }
}

async fn active_item(state: &AppState, id: Uuid) -> Result<ServiceCatalogItem, WebError> {
    Ok(catalog::get_by_id(&state.pool, id)
        .await?
        .filter(|item| item.is_active)
        .ok_or_else(|| ApiError::NotFound("service catalog item not found".into()))?)
}

/// `checked` overrides the requester's saved progress (to redisplay
/// exactly what they just submitted alongside `error`).
async fn render_item(
    state: &AppState,
    user: &User,
    mut item: ServiceCatalogItem,
    checked: Option<Vec<Uuid>>,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "catalog").await?;
    let definition = workflow_definitions::get_by_id(&state.pool, item.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let questions = preview_questions(&definition.graph);
    let details = item.details();
    let chain: Vec<servcat_model::ApprovalStepSpec> =
        servcat_db::repositories::approval_chains::service_steps(&state.pool, item.id)
            .await?
            .iter()
            .map(|s| s.spec())
            .collect();
    apply_chain_label(&mut item, Some(&chain));

    let checklist = checklists::get_for_service(&state.pool, item.id).await?;
    let self_help = match self_help::gating_checklist(&item, checklist.as_ref()) {
        Some(gating) => {
            let checked = match checked {
                Some(checked) => checked,
                None => self_help::draft_for(&state.pool, gating, user.id).await?,
            };
            Some(build_panel(gating, &checked, error))
        }
        None => None,
    };

    Ok(html(CatalogItemTemplate {
        layout,
        item,
        details,
        questions,
        self_help,
    }))
}

async fn item_detail(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    let item = active_item(&state, id).await?;
    let checklist = checklists::get_for_service(&state.pool, item.id).await?;
    if let Some(gating) = self_help::gating_checklist(&item, checklist.as_ref()) {
        self_help::record_view(&state.pool, &item, gating, user.id).await?;
    }
    render_item(&state, &user, item, None, None).await
}

/// The self-help panel's fields, as posted by both its "Request" and "Save
/// my progress" buttons. Parsed by hand because `item` repeats (one per
/// checked box), which `axum::Form`'s deserializer can't collect.
struct SelfHelpForm {
    checklist_version: Option<i32>,
    items: Vec<Uuid>,
    bypass: Option<String>,
}

impl SelfHelpForm {
    fn parse(body: &[u8]) -> Self {
        let mut form = SelfHelpForm {
            checklist_version: None,
            items: Vec::new(),
            bypass: None,
        };
        for (key, value) in url::form_urlencoded::parse(body) {
            match key.as_ref() {
                "checklist_version" => form.checklist_version = value.parse().ok(),
                "item" => form.items.extend(value.parse::<Uuid>().ok()),
                "bypass" if !value.is_empty() => form.bypass = Some(value.into_owned()),
                _ => {}
            }
        }
        form
    }

    fn attestation(&self) -> SelfHelpAttestation {
        SelfHelpAttestation {
            checklist_version: self.checklist_version,
            checked_item_ids: self.items.clone(),
            bypass_reason_code: self.bypass.clone(),
        }
    }
}

async fn start_request(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, WebError> {
    let form = SelfHelpForm::parse(&body);
    let deps = orchestrator::Deps::from_state(&state);
    match orchestrator::start_instance(&deps, id, &user, Some(&form.attestation())).await {
        Ok(instance) => Ok(Redirect::to(&format!("/requests/{}", instance.id)).into_response()),
        Err(ApiError::Unprocessable { message, .. }) => {
            let item = active_item(&state, id).await?;
            let checklist = checklists::get_for_service(&state.pool, item.id).await?;
            // Keep what they checked (unless the list itself changed under
            // them, in which case those ids no longer mean anything).
            let current_version = checklist.as_ref().map(|c| c.checklist.version);
            let checked = (form.checklist_version == current_version).then(|| form.items.clone());
            if let (Some(gating), Some(version)) = (
                self_help::gating_checklist(&item, checklist.as_ref()),
                form.checklist_version,
            ) && version == gating.checklist.version
            {
                self_help::save_progress(&state.pool, &item, gating, user.id, version, &form.items)
                    .await?;
            }
            let page = render_item(&state, &user, item, checked, Some(message)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(err) => Err(err.into()),
    }
}

/// Saves the requester's checks. `static/self_help.js` calls this in the
/// background (with `X-Requested-With: fetch`, answered with a small JSON
/// body); without JS it's the panel's "Save my progress" button, answered
/// by re-rendering the page with the Request button now enabled if every
/// required step is checked.
async fn save_checklist_progress(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    let form = SelfHelpForm::parse(&body);
    let is_fetch = headers
        .get("x-requested-with")
        .is_some_and(|v| v.as_bytes() == b"fetch");
    let item = active_item(&state, id).await?;
    let checklist = checklists::get_for_service(&state.pool, item.id).await?;
    let gating = self_help::gating_checklist(&item, checklist.as_ref())
        .ok_or_else(|| ApiError::NotFound("this service has no self-help checklist".into()))?;

    let result = self_help::save_progress(
        &state.pool,
        &item,
        gating,
        user.id,
        form.checklist_version.unwrap_or(-1),
        &form.items,
    )
    .await;
    match (result, is_fetch) {
        (Ok(complete), true) => Ok(Json(json!({ "complete": complete })).into_response()),
        (Ok(_), false) => Ok(Redirect::to(&format!("/catalog/{id}#self-help")).into_response()),
        (Err(ApiError::Unprocessable { message, .. }), true) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": message })),
        )
            .into_response()),
        (Err(ApiError::Unprocessable { message, .. }), false) => {
            let page = render_item(&state, &user, item, None, Some(message)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        (Err(err), _) => Err(err.into()),
    }
}
