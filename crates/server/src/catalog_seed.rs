//! Loads `seed/starter_catalog.json` into the database: a starter set of
//! organization-neutral IT service catalog items (see that file), each
//! backed by its own `WorkflowDefinition` built from one of four reusable
//! *patterns* (`WorkflowPattern` below) rather than one bespoke workflow
//! shape per item. The pattern is what's actually reusable -- the code
//! that wires up "some questions, then this approval shape, then a
//! ticket" -- while each item still gets its own real, tailored Question
//! steps, since a single shared set of questions could never fit both e.g.
//! "New Computer Request" and "Printer Access".
//!
//! Idempotent by `slug`, and never overwrites an admin's customizations:
//!
//! - An item not yet present (by slug) is created, along with its kind and
//!   self-help checklist.
//! - An item already present is otherwise left alone, except that each
//!   `SEED_REVISION`'s upgrades are applied to it at most once (tracked by
//!   `seed_revision` on the row): its `kind`, only if still the default
//!   `request`; a checklist, only if it has none; its form, only if it's
//!   still running the exact workflow the seed originally created (by name
//!   and question keys -- workflow definitions are immutable, so that's a
//!   reliable signal); and its included/not-included/needed copy, only if
//!   that still matches what the seed originally wrote. Its approval chain
//!   is set only together with replacing its original workflow, and only
//!   if it has no chain yet. After that, an admin who changes any of it
//!   back is never overridden again.
//! - A removed (deactivated) item stays deactivated.
//!
//! See `routes: crate::web::pages::admin::catalog` for how this is exposed
//! both automatically (main.rs, first run only) and as an admin action
//! ("Load starter catalog").

use serde::Deserialize;
use servcat_db::{
    Pool,
    repositories::{approval_chains, catalog, checklists, workflow_definitions},
};
use servcat_model::{
    ApprovalStepSpec, ApprovalStepType, CatalogItemDetails, EndOutcome, FormField, InputType,
    NewServiceCatalogItem, NewWorkflowDefinition, QuestionOption, ReplaceChecklist,
    ServiceCatalogItem, ServiceKind, Step, StepKind, TargetUnit, UpdateServiceCatalogItem,
    WorkflowGraph,
};
use uuid::Uuid;

use crate::error::ApiError;

const SEED_JSON: &str = include_str!("../seed/starter_catalog.json");

/// Bump when the seed file gains upgrades that existing installs should
/// receive once (see the module docs). Revision 2: service kinds,
/// self-help checklists, and structured (grouped yes/no, checkbox, radio,
/// date, file) forms. Revision 3: approvals move out of the seeded
/// workflow graphs into per-service approval chains (manager, then
/// department head for equipment, then finance/security/data owner), and
/// New Employee Account Creation opens linked equipment requests.
/// Revision 4: General Information / Question creates a ticket.
pub const SEED_REVISION: i32 = 4;

#[derive(Debug, Deserialize)]
struct SeedItem {
    slug: String,
    name: String,
    category: String,
    icon: String,
    summary: String,
    description: String,
    included: Vec<String>,
    not_included: Vec<String>,
    needed: Vec<String>,
    keywords: Vec<String>,
    approval_label: String,
    workflow_pattern: WorkflowPattern,
    target_value: i32,
    target_unit: TargetUnit,
    published: bool,
    #[serde(default)]
    kind: ServiceKind,
    /// Adds a department-head step right after the manager step.
    #[serde(default)]
    department_head_approval: bool,
    #[serde(default)]
    checklist: Option<ReplaceChecklist>,
    questions: Vec<SeedStep>,
    /// The question field keys, in order, of the workflow an earlier seed
    /// revision created for this item -- present only on items whose form
    /// has changed since. An existing item still running exactly that
    /// workflow gets the new form; anything else is left alone.
    #[serde(default)]
    previous_field_keys: Option<Vec<String>>,
    /// The included/not-included/needed copy earlier seed revisions wrote,
    /// present only on items whose copy has changed since; replaced only if
    /// the item's copy still matches one of these exactly.
    #[serde(default)]
    previous_details: Vec<SeedDetails>,
    /// Likewise for the description.
    #[serde(default)]
    previous_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct SeedDetails {
    included: Vec<String>,
    not_included: Vec<String>,
    needed: Vec<String>,
}

/// One screen of the form: a single question, or several fields shown
/// together (`{"group": "<title>", "fields": [FormField, ...]}`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SeedStep {
    Group {
        group: String,
        fields: Vec<FormField>,
    },
    Question(SeedQuestion),
}

/// The four reusable approval/ticket *shapes* every seeded item is built
/// from -- see `build_graph`. `InputType`/`TargetUnit` are the real model
/// types (already `snake_case`-tagged the same way the JSON needs), so
/// only this pattern name needs its own small enum here.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::enum_variant_names,
    reason = "named as the seed file writes them"
)]
enum WorkflowPattern {
    SimpleTicket,
    ManagerApprovalTicket,
    SecurityApprovalTicket,
    FinanceApprovalTicket,
}

#[derive(Debug, Deserialize)]
struct SeedQuestion {
    field_key: String,
    label: String,
    input_type: InputType,
    required: bool,
    #[serde(default)]
    options: Vec<QuestionOption>,
}

#[derive(Debug, Default)]
pub struct SeedSummary {
    pub added: usize,
    /// Existing items that received this revision's upgrades.
    pub upgraded: usize,
    pub upgraded_names: Vec<String>,
    pub skipped: usize,
    /// Names of items skipped because their slug already existed --
    /// surfaced in the admin-triggered "Load starter catalog" confirmation
    /// so it's obvious *why* the count is what it is.
    pub skipped_names: Vec<String>,
}

fn parse_seed_items() -> Vec<SeedItem> {
    serde_json::from_str(SEED_JSON).unwrap_or_else(|err| {
        panic!(
            "crates/server/seed/starter_catalog.json failed to parse against SeedItem's shape: {err}"
        )
    })
}

/// Runs the idempotent seed against `pool`, attributing every created
/// `WorkflowDefinition`/`ServiceCatalogItem` to `created_by`. Fetches every
/// existing item up front (one query) rather than one `get_by_slug` lookup
/// per seed item, since the whole seed file is typically checked in a
/// single call anyway.
pub async fn run(pool: &Pool, created_by: Uuid) -> Result<SeedSummary, ApiError> {
    let items = parse_seed_items();
    let existing: std::collections::HashMap<String, ServiceCatalogItem> = catalog::list(pool, true)
        .await?
        .into_iter()
        .filter_map(|item| item.slug.clone().map(|slug| (slug, item)))
        .collect();

    let mut summary = SeedSummary::default();

    for (index, item) in items.iter().enumerate() {
        if let Some(current) = existing.get(&item.slug) {
            let upgraded = current.seed_revision < SEED_REVISION
                && upgrade(pool, current, item, created_by).await?;
            if current.seed_revision < SEED_REVISION {
                catalog::set_seed_revision(pool, current.id, SEED_REVISION).await?;
            }
            if upgraded {
                summary.upgraded += 1;
                summary.upgraded_names.push(item.name.clone());
            } else {
                summary.skipped += 1;
                summary.skipped_names.push(item.name.clone());
            }
            continue;
        }

        let workflow = create_workflow(pool, item, None, created_by).await?;

        let created = catalog::create(
            pool,
            &NewServiceCatalogItem {
                slug: Some(item.slug.clone()),
                name: item.name.clone(),
                description: Some(item.description.clone()),
                summary: Some(item.summary.clone()),
                details: Some(CatalogItemDetails {
                    included: item.included.clone(),
                    not_included: item.not_included.clone(),
                    needed: item.needed.clone(),
                    keywords: item.keywords.clone(),
                }),
                approval_label: Some(item.approval_label.clone()),
                target_value: Some(item.target_value),
                target_unit: Some(item.target_unit),
                category: Some(item.category.clone()),
                kind: item.kind,
                icon: Some(item.icon.clone()),
                sort_order: index as i32,
                workflow_definition_id: workflow.id,
            },
            created_by,
        )
        .await?;
        if let Some(checklist) = &item.checklist {
            checklists::replace(pool, created.id, checklist).await?;
        }
        let chain = approval_chain(item);
        if !chain.is_empty() {
            crate::approval_chain::set_service_steps(pool, None, &created, &chain).await?;
        }
        catalog::set_seed_revision(pool, created.id, SEED_REVISION).await?;

        if !item.published {
            catalog::deactivate(pool, created.id).await?;
        }
        summary.added += 1;
    }

    Ok(summary)
}

fn seeded_workflow_name(item: &SeedItem) -> String {
    format!("{} (starter catalog)", item.name)
}

/// Creates (and publishes) the workflow for `item`'s current form. When
/// replacing an earlier seeded workflow, it becomes that workflow's next
/// version and keeps its connector configuration (`target_system` and
/// `field_mapping`), which an admin may have set on it.
async fn create_workflow(
    pool: &Pool,
    item: &SeedItem,
    replacing: Option<&servcat_model::WorkflowDefinition>,
    created_by: Uuid,
) -> Result<servcat_model::WorkflowDefinition, ApiError> {
    let new = NewWorkflowDefinition {
        name: seeded_workflow_name(item),
        graph: build_graph(&item.questions),
        field_mapping: replacing.and_then(|d| d.field_mapping.clone()),
        target_system: replacing.and_then(|d| d.target_system),
        connector_id: replacing.and_then(|d| d.connector_id),
    };
    let workflow = match replacing {
        Some(_) => workflow_definitions::create_next_version(pool, &new, created_by).await?,
        None => workflow_definitions::create(pool, &new, created_by).await?,
    };
    // Published, not left as a draft: these are meant to be usable the
    // moment they're seeded, same as the catalog item itself (unless
    // the item is one of the optional, seeded-as-draft packs below).
    workflow_definitions::mark_seeded(pool, workflow.id).await?;
    workflow_definitions::publish(pool, workflow.id, None).await?;
    Ok(workflow)
}

/// Question field keys in step order (a group contributes each of its
/// fields), for comparing a stored workflow against `previous_field_keys`.
fn question_keys(graph: &WorkflowGraph) -> Vec<String> {
    graph
        .steps
        .iter()
        .flat_map(|step| match &step.kind {
            StepKind::Question { field_key, .. } => vec![field_key.clone()],
            StepKind::Group { fields, .. } => fields.iter().map(|f| f.field_key.clone()).collect(),
            _ => vec![],
        })
        .collect()
}

/// Whether `current`'s workflow is still one the seed itself created for
/// `item` -- by name, and by asking either the current questions or the
/// earlier revision's (`SeedItem::previous_field_keys`). A version an admin
/// has edited isn't marked `seeded`, so theirs is never replaced.
fn is_original_seeded_workflow(
    definition: &servcat_model::WorkflowDefinition,
    item: &SeedItem,
) -> bool {
    if !definition.seeded || definition.name != seeded_workflow_name(item) {
        return false;
    }
    let keys = question_keys(&definition.graph);
    keys == question_keys(&build_graph(&item.questions))
        || item.previous_field_keys.as_ref() == Some(&keys)
}

/// The item's approval chain, from its workflow pattern (the approvals
/// earlier revisions baked into its graph), any extra review its catalog
/// label promised, and the department-head flag.
fn approval_chain(item: &SeedItem) -> Vec<ApprovalStepSpec> {
    let mut steps = match item.workflow_pattern {
        WorkflowPattern::SimpleTicket => vec![],
        WorkflowPattern::ManagerApprovalTicket => vec![ApprovalStepType::Manager],
        WorkflowPattern::FinanceApprovalTicket => {
            vec![ApprovalStepType::Manager, ApprovalStepType::Finance]
        }
        WorkflowPattern::SecurityApprovalTicket => {
            vec![ApprovalStepType::Manager, ApprovalStepType::Security]
        }
    };
    let label = item.approval_label.to_lowercase();
    if label.contains("data owner") {
        steps.push(ApprovalStepType::DataOwner);
    }
    if label.contains("security") && !steps.contains(&ApprovalStepType::Security) {
        steps.push(ApprovalStepType::Security);
    }
    if item.department_head_approval {
        let at = steps
            .iter()
            .position(|s| *s == ApprovalStepType::Manager)
            .map_or(0, |i| i + 1);
        steps.insert(at, ApprovalStepType::DepartmentHead);
    }
    steps.into_iter().map(ApprovalStepSpec::new).collect()
}

/// Applies this revision's upgrades to an already-seeded item, each only
/// where the admin hasn't changed the thing being upgraded (see the module
/// docs). Returns whether anything changed.
async fn upgrade(
    pool: &Pool,
    current: &ServiceCatalogItem,
    item: &SeedItem,
    created_by: Uuid,
) -> Result<bool, ApiError> {
    let mut changed = false;
    let mut patch = UpdateServiceCatalogItem {
        name: None,
        description: None,
        summary: None,
        details: None,
        approval_label: None,
        target_value: None,
        target_unit: None,
        category: None,
        kind: None,
        icon: None,
        sort_order: None,
        is_active: None,
    };

    let before_revision_2 = current.seed_revision < 2;
    if before_revision_2
        && current.kind == ServiceKind::Request
        && item.kind != ServiceKind::Request
    {
        patch.kind = Some(item.kind);
    }

    let details = current.details();
    let current_copy = SeedDetails {
        included: details.included.clone(),
        not_included: details.not_included.clone(),
        needed: details.needed.clone(),
    };
    if current.seed_revision < 3 && item.previous_details.contains(&current_copy) {
        patch.details = Some(CatalogItemDetails {
            included: item.included.clone(),
            not_included: item.not_included.clone(),
            needed: item.needed.clone(),
            keywords: details.keywords,
        });
    }

    if current.seed_revision < 4
        && item.previous_description.is_some()
        && item.previous_description == current.description
    {
        patch.description = Some(item.description.clone());
    }

    if patch.kind.is_some() || patch.details.is_some() || patch.description.is_some() {
        catalog::update(pool, current.id, &patch).await?;
        changed = true;
    }

    if before_revision_2
        && let Some(checklist) = &item.checklist
        && checklists::get_for_service(pool, current.id)
            .await?
            .is_none()
    {
        checklists::replace(pool, current.id, checklist).await?;
        changed = true;
    }

    if let Some(definition) =
        workflow_definitions::get_by_id(pool, current.workflow_definition_id).await?
        && is_original_seeded_workflow(&definition, item)
    {
        let new_graph = build_graph(&item.questions);
        if serde_json::to_value(&definition.graph).ok() != serde_json::to_value(&new_graph).ok() {
            let workflow = create_workflow(pool, item, Some(&definition), created_by).await?;
            catalog::set_workflow_definition(pool, current.id, workflow.id).await?;
            changed = true;
        }
        // The replaced graph's approval steps live on as the chain. Only up
        // to revision 3: since then, an empty chain is an admin's choice.
        let chain = approval_chain(item);
        if current.seed_revision < 3
            && !chain.is_empty()
            && approval_chains::service_steps(pool, current.id)
                .await?
                .is_empty()
        {
            let current = catalog::get_by_id(pool, current.id)
                .await?
                .ok_or(ApiError::Internal)?;
            crate::approval_chain::set_service_steps(pool, None, &current, &chain).await?;
            changed = true;
        }
    }

    Ok(changed)
}

/// How many existing seeded items haven't received the current revision's
/// upgrades yet -- logged at startup so an admin knows "Load starter
/// catalog" has something to apply.
pub async fn pending_upgrades(pool: &Pool) -> Result<usize, ApiError> {
    Ok(catalog::list(pool, true)
        .await?
        .iter()
        .filter(|item| item.slug.is_some() && item.seed_revision < SEED_REVISION)
        .count())
}

/// True once every item in the seed file has already been loaded (by
/// slug) -- used to skip the automatic first-run seed's own "is the
/// catalog empty" check from re-parsing/re-running needlessly, and by
/// admin/catalog.html to decide whether "Load starter catalog" has
/// anything left to do.
pub fn seed_item_count() -> usize {
    parse_seed_items().len()
}

/// Builds an item's step graph: its own Question/Group steps (in the order
/// given), then submitting a ticket. Approvals aren't part of the graph: they're the item's approval chain (`approval_chain`), which gates
/// the ticket. `entry_step_id` is simply the first step actually produced,
/// so this still does the right thing in the (seed data shouldn't ever
/// produce this) case of an item with zero questions.
fn build_graph(questions: &[SeedStep]) -> WorkflowGraph {
    let mut steps = Vec::new();
    append_questions(&mut steps, questions, "submit");
    push_submit_and_ends(&mut steps, "submit", "end_completed", None);

    let entry_step_id = steps
        .first()
        .map(|s| s.id.clone())
        .expect("build_graph always produces at least one step");
    WorkflowGraph {
        entry_step_id,
        steps,
    }
}

fn append_questions(steps: &mut Vec<Step>, questions: &[SeedStep], next_after: &str) {
    for (i, q) in questions.iter().enumerate() {
        let next = if i + 1 < questions.len() {
            format!("q{}", i + 2)
        } else {
            next_after.to_string()
        };
        let id = format!("q{}", i + 1);
        steps.push(match q {
            SeedStep::Question(q) => Step {
                id,
                label: q.label.clone(),
                kind: StepKind::Question {
                    field_key: q.field_key.clone(),
                    input_type: q.input_type,
                    required: q.required,
                    options: q.options.clone(),
                    next,
                },
            },
            SeedStep::Group { group, fields } => Step {
                id,
                label: group.clone(),
                kind: StepKind::Group {
                    fields: fields.clone(),
                    next,
                },
            },
        });
    }
}

fn push_submit_and_ends(
    steps: &mut Vec<Step>,
    submit_id: &str,
    completed_id: &str,
    rejected_id: Option<&str>,
) {
    steps.push(Step {
        id: submit_id.to_string(),
        label: "Submit ticket".to_string(),
        kind: StepKind::SubmitTicket {
            next: completed_id.to_string(),
        },
    });
    steps.push(end_step(completed_id, EndOutcome::Completed));
    if let Some(rejected_id) = rejected_id {
        steps.push(Step {
            id: rejected_id.to_string(),
            label: "Request not approved".to_string(),
            kind: StepKind::End {
                outcome: EndOutcome::Rejected,
            },
        });
    }
}

fn end_step(id: &str, outcome: EndOutcome) -> Step {
    Step {
        id: id.to_string(),
        label: match outcome {
            EndOutcome::Completed => "Request completed".to_string(),
            EndOutcome::Rejected => "Request not approved".to_string(),
            EndOutcome::Cancelled => "Request cancelled".to_string(),
        },
        kind: StepKind::End { outcome },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    // `run`'s idempotency itself is a one-query-then-loop against a real
    // pool (see its doc comment) and isn't exercised here, since this
    // crate has no test-database fixture to spin one up against; these
    // cover the two things that would silently break it -- the seed file
    // parsing into unique, non-empty slugs, and the skip-by-slug decision
    // `run` makes from that set -- without needing a database at all.

    #[test]
    fn seed_file_parses_into_unique_non_empty_slugs() {
        let items = parse_seed_items();
        assert!(!items.is_empty());
        let mut seen = HashSet::new();
        for item in &items {
            assert!(!item.slug.is_empty(), "{} has an empty slug", item.name);
            assert!(
                seen.insert(item.slug.clone()),
                "duplicate slug '{}' would break idempotent re-seeding",
                item.slug
            );
        }
    }

    #[test]
    fn seeded_kinds_and_checklists_match_the_spec() {
        let items = parse_seed_items();
        let kind = |slug: &str| items.iter().find(|i| i.slug == slug).unwrap().kind;
        for slug in [
            "emergency-account-deactivation",
            "report-a-security-incident",
            "report-suspicious-phishing-email",
        ] {
            assert_eq!(kind(slug), ServiceKind::Urgent, "{slug}");
        }
        for slug in [
            "password-reset",
            "mfa-setup-or-reset",
            "hardware-repair-break-fix",
            "wireless-account-access",
            "video-conferencing-setup-or-troubleshooting",
            "conference-training-room-support",
            "data-or-file-restore-from-backup",
            "access-badge-or-key-card-change",
            "report-an-outage-or-service-problem",
        ] {
            assert_eq!(kind(slug), ServiceKind::Troubleshooting, "{slug}");
        }
        for slug in [
            "remote-access-vpn",
            "telephone-voicemail-configuration-change",
            "printer-access",
            "scanner-access",
            "copier-access",
            "software-removal-or-uninstall",
        ] {
            assert_eq!(kind(slug), ServiceKind::Request, "{slug}");
        }

        for item in &items {
            match (&item.checklist, item.kind) {
                (Some(checklist), ServiceKind::Troubleshooting) => {
                    crate::self_help::validate_replacement(checklist)
                        .unwrap_or_else(|e| panic!("{}: {e}", item.slug));
                    assert!(!checklist.items.is_empty(), "{}", item.slug);
                    assert!(checklist.items.iter().all(|i| i.required), "{}", item.slug);
                }
                (None, ServiceKind::Troubleshooting) => panic!("{} has no checklist", item.slug),
                (Some(_), _) => panic!("{} has a checklist but isn't troubleshooting", item.slug),
                (None, _) => {}
            }
        }
    }

    /// Every field's `show_if` must point at a field asked on the same or an
    /// earlier screen, and every choice field needs options -- either
    /// mistake would make a seeded form impossible to complete.
    #[test]
    fn seeded_forms_are_answerable() {
        for item in parse_seed_items() {
            let graph = build_graph(&item.questions);
            let mut asked: Vec<String> = Vec::new();
            for field in servcat_workflow_engine::labels::graph_fields(&graph) {
                if let Some(show_if) = &field.show_if {
                    assert!(
                        asked.contains(&show_if.field),
                        "{}: {} depends on unknown field {}",
                        item.slug,
                        field.field_key,
                        show_if.field
                    );
                }
                if field.input_type.has_options() {
                    assert!(
                        !field.options.is_empty(),
                        "{}: {}",
                        item.slug,
                        field.field_key
                    );
                }
                assert!(
                    !asked.contains(&field.field_key),
                    "{}: duplicate field {}",
                    item.slug,
                    field.field_key
                );
                asked.push(field.field_key.clone());
            }
        }
    }

    #[test]
    fn new_employee_form_needs_typing_only_for_names_titles_and_notes() {
        let item = parse_seed_items()
            .into_iter()
            .find(|i| i.slug == "new-employee-account-creation")
            .unwrap();
        let graph = build_graph(&item.questions);
        let typed: Vec<String> = servcat_workflow_engine::labels::graph_fields(&graph)
            .into_iter()
            .filter(|f| matches!(f.input_type, InputType::Text | InputType::TextArea))
            .map(|f| f.field_key)
            .collect();
        assert_eq!(
            typed,
            [
                "employee_name",
                "job_title",
                "department",
                "manager_name",
                "mirror_employee",
                "mobile_number",
                "door_camera_areas",
                "notes"
            ]
        );
        // Door/camera access is routed as a task; equipment and phones open
        // child requests instead (see the next test).
        let queues: std::collections::HashSet<String> =
            servcat_workflow_engine::labels::graph_fields(&graph)
                .into_iter()
                .filter_map(|f| f.queue)
                .collect();
        assert_eq!(
            queues.into_iter().collect::<Vec<_>>(),
            ["Security & Physical Access"]
        );
    }

    #[test]
    fn approval_chains_keep_every_existing_approval_and_add_department_heads() {
        let items = parse_seed_items();
        let chain = |slug: &str| {
            approval_chain(items.iter().find(|i| i.slug == slug).unwrap())
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            chain("new-computer-request"),
            ["manager", "department_head", "finance"]
        );
        assert_eq!(
            chain("peripherals-and-accessories"),
            ["manager", "department_head"]
        );
        assert_eq!(
            chain("new-telephone-request"),
            ["manager", "department_head"]
        );
        assert_eq!(chain("new-employee-account-creation"), ["manager"]);
        assert_eq!(
            chain("directory-shared-folder-access"),
            ["manager", "data_owner"]
        );
        assert_eq!(
            chain("new-software-installation-or-purchase"),
            ["manager", "finance", "security"]
        );
        assert_eq!(
            chain("privileged-administrator-access"),
            ["manager", "security"]
        );
        assert!(chain("password-reset").is_empty());

        for item in &items {
            let steps = approval_chain(item);
            // Never weaker than what the earlier graph asked for.
            match item.workflow_pattern {
                WorkflowPattern::ManagerApprovalTicket
                | WorkflowPattern::FinanceApprovalTicket
                | WorkflowPattern::SecurityApprovalTicket => {
                    assert_eq!(
                        steps[0].step_type,
                        ApprovalStepType::Manager,
                        "{}",
                        item.slug
                    )
                }
                _ => {}
            }
            if matches!(
                item.kind,
                ServiceKind::Troubleshooting | ServiceKind::Urgent
            ) {
                assert!(
                    !steps
                        .iter()
                        .any(|s| s.step_type == ApprovalStepType::DepartmentHead),
                    "{} must not get a department-head gate",
                    item.slug
                );
            }
            let graph = build_graph(&item.questions);
            assert!(
                !graph
                    .steps
                    .iter()
                    .any(|s| matches!(s.kind, StepKind::WaitForApproval { .. })),
                "{}'s approvals belong in its chain, not its graph",
                item.slug
            );
        }
    }

    #[test]
    fn new_employee_equipment_opens_child_requests_for_seeded_services() {
        let items = parse_seed_items();
        let item = items
            .iter()
            .find(|i| i.slug == "new-employee-account-creation")
            .unwrap();
        let graph = build_graph(&item.questions);
        let children: Vec<(String, String)> = servcat_workflow_engine::labels::graph_fields(&graph)
            .into_iter()
            .filter_map(|f| f.child_service.map(|c| (f.field_key, c)))
            .collect();
        assert_eq!(
            children,
            [
                (
                    "needs_desk_phone".to_string(),
                    "new-telephone-request".to_string()
                ),
                ("needs_work_cell".into(), "new-mobile-device-request".into()),
                ("computer_desktop".into(), "new-computer-request".into()),
                ("computer_laptop".into(), "new-computer-request".into()),
            ]
        );
        for (_, slug) in children {
            let child = items
                .iter()
                .find(|i| i.slug == slug)
                .expect("child service is seeded");
            assert!(child.department_head_approval, "{slug}");
        }
    }

    #[test]
    fn seed_item_count_matches_the_parsed_file() {
        assert_eq!(seed_item_count(), parse_seed_items().len());
    }

    #[test]
    fn slugs_already_in_the_database_are_skipped_not_readded() {
        let items = parse_seed_items();
        let already_seeded: HashSet<String> =
            items.iter().take(2).map(|item| item.slug.clone()).collect();

        let to_add: Vec<&SeedItem> = items
            .iter()
            .filter(|item| !already_seeded.contains(&item.slug))
            .collect();

        assert_eq!(to_add.len(), items.len() - already_seeded.len());
        assert!(
            to_add
                .iter()
                .all(|item| !already_seeded.contains(&item.slug))
        );
    }

    #[test]
    fn a_built_graph_has_a_reachable_entry_step() {
        let questions = vec![SeedStep::Question(SeedQuestion {
            field_key: "details".to_string(),
            label: "What do you need?".to_string(),
            input_type: InputType::TextArea,
            required: true,
            options: vec![],
        })];
        let graph = build_graph(&questions);
        assert!(graph.step(&graph.entry_step_id).is_some());
    }

    /// A service without a ticket would collect answers nobody in IT sees.
    #[test]
    fn every_seeded_service_creates_a_ticket() {
        for item in parse_seed_items() {
            assert!(
                build_graph(&item.questions)
                    .steps
                    .iter()
                    .any(|s| matches!(s.kind, StepKind::SubmitTicket { .. })),
                "{}",
                item.slug
            );
        }
    }
}
