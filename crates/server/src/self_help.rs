//! The self-help gate on `troubleshooting` catalog items. `evaluate` is the
//! one decision every entry point (the web UI's request form and `POST
//! /api/instances`) goes through, from `orchestrator::start_instance` --
//! the UI disabling its Request button is a convenience, never the check.
//!
//! The rest of this module is the bookkeeping around it: a requester's
//! saved progress (so a refresh doesn't lose their checks) and the
//! `checklist_event` rows behind the per-service deflection report.

use std::collections::HashSet;

use servcat_db::{
    Pool,
    repositories::{audit, checklists},
};
use servcat_model::{
    ChecklistEventKind, ChecklistReport, ChecklistWithItems, NewAuditLogEntry, ReplaceChecklist,
    SelfHelpAttestation, SelfHelpRecord, SelfHelpRecordBypass, SelfHelpRecordItem,
    ServiceCatalogItem, ServiceKind,
};
use uuid::Uuid;

use crate::error::ApiError;

/// The checklist that gates requesting `item`, if any: only a
/// `troubleshooting` item, only while its checklist is active, and only if
/// that checklist actually has something to attest to (an empty checklist
/// would otherwise make the service impossible to request).
pub fn gating_checklist<'a>(
    item: &ServiceCatalogItem,
    checklist: Option<&'a ChecklistWithItems>,
) -> Option<&'a ChecklistWithItems> {
    if item.kind != ServiceKind::Troubleshooting {
        return None;
    }
    checklist.filter(|c| c.checklist.active && (!c.items.is_empty() || !c.bypasses.is_empty()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    Missing,
    StaleVersion { current: i32 },
    UncheckedItems(Vec<String>),
    UnknownBypass(String),
}

impl From<GateError> for ApiError {
    fn from(err: GateError) -> Self {
        let message = match err {
            GateError::Missing => "this service asks you to work through its self-help steps \
                 first: include a self_help attestation (the checklist version and every required \
                 item id, or a bypass reason code)"
                .to_string(),
            GateError::StaleVersion { current } => format!(
                "the self-help steps for this service changed since you loaded them (now version \
                 {current}); review them again before requesting"
            ),
            GateError::UncheckedItems(labels) => format!(
                "confirm every self-help step before requesting; still unchecked: {}",
                labels.join("; ")
            ),
            GateError::UnknownBypass(code) => {
                format!("'{code}' is not one of this service's bypass reasons")
            }
        };
        ApiError::Unprocessable {
            message,
            field_errors: Vec::new(),
        }
    }
}

/// Decides whether `attestation` gets past `checklist`, returning the
/// snapshot to store on the instance and the event to record. A valid
/// bypass reason is accepted regardless of version (it doesn't depend on
/// which items the requester saw); checked items must match the current
/// version exactly. Checked ids that aren't on the checklist are ignored.
pub fn evaluate(
    checklist: &ChecklistWithItems,
    attestation: Option<&SelfHelpAttestation>,
) -> Result<(SelfHelpRecord, ChecklistEventKind), GateError> {
    let attestation = attestation.ok_or(GateError::Missing)?;
    let checked: HashSet<Uuid> = attestation.checked_item_ids.iter().copied().collect();
    let items = checklist
        .items
        .iter()
        .map(|item| SelfHelpRecordItem {
            label: item.label.clone(),
            checked: checked.contains(&item.id),
        })
        .collect();

    if let Some(code) = attestation
        .bypass_reason_code
        .as_deref()
        .filter(|c| !c.is_empty())
    {
        let bypass = checklist
            .bypasses
            .iter()
            .find(|b| b.reason_code == code)
            .ok_or_else(|| GateError::UnknownBypass(code.to_string()))?;
        return Ok((
            SelfHelpRecord {
                checklist_version: checklist.checklist.version,
                items,
                bypass: Some(SelfHelpRecordBypass {
                    reason_code: bypass.reason_code.clone(),
                    label: bypass.label.clone(),
                }),
            },
            ChecklistEventKind::Bypassed,
        ));
    }

    match attestation.checklist_version {
        None => return Err(GateError::Missing),
        Some(v) if v != checklist.checklist.version => {
            return Err(GateError::StaleVersion {
                current: checklist.checklist.version,
            });
        }
        Some(_) => {}
    }

    let unchecked: Vec<String> = checklist
        .items
        .iter()
        .filter(|item| item.required && !checked.contains(&item.id))
        .map(|item| item.label.clone())
        .collect();
    if !unchecked.is_empty() {
        return Err(GateError::UncheckedItems(unchecked));
    }

    Ok((
        SelfHelpRecord {
            checklist_version: checklist.checklist.version,
            items,
            bypass: None,
        },
        ChecklistEventKind::Submitted,
    ))
}

/// Whether every required item is among `checked`.
pub fn is_complete(checklist: &ChecklistWithItems, checked: &[Uuid]) -> bool {
    checklist
        .required_item_ids()
        .all(|id| checked.contains(&id))
}

/// The requester's saved checked ids for the current version (an empty
/// list if they have none, or saved against an older version).
pub async fn draft_for(
    pool: &Pool,
    checklist: &ChecklistWithItems,
    user_id: Uuid,
) -> Result<Vec<Uuid>, ApiError> {
    Ok(
        match checklists::get_draft(pool, user_id, checklist.checklist.id).await? {
            Some((version, ids)) if version == checklist.checklist.version => ids,
            _ => Vec::new(),
        },
    )
}

/// Saves `checked` as the requester's progress and, the first time it
/// becomes complete for this version, records a `completed` event. Returns
/// whether it's complete. A stale `version` is rejected rather than saved,
/// since those ids may not mean what they did.
pub async fn save_progress(
    pool: &Pool,
    item: &ServiceCatalogItem,
    checklist: &ChecklistWithItems,
    user_id: Uuid,
    version: i32,
    checked: &[Uuid],
) -> Result<bool, ApiError> {
    if version != checklist.checklist.version {
        return Err(GateError::StaleVersion {
            current: checklist.checklist.version,
        }
        .into());
    }
    let known: Vec<Uuid> = checked
        .iter()
        .copied()
        .filter(|id| checklist.items.iter().any(|i| i.id == *id))
        .collect();
    checklists::save_draft(pool, user_id, checklist.checklist.id, version, &known).await?;

    let complete = is_complete(checklist, &known);
    if complete
        && !checklists::has_event(
            pool,
            item.id,
            user_id,
            version,
            ChecklistEventKind::Completed,
        )
        .await?
    {
        checklists::record_event(
            pool,
            item.id,
            user_id,
            version,
            ChecklistEventKind::Completed,
        )
        .await?;
    }
    Ok(complete)
}

pub async fn record_view(
    pool: &Pool,
    item: &ServiceCatalogItem,
    checklist: &ChecklistWithItems,
    user_id: Uuid,
) -> Result<(), ApiError> {
    checklists::record_event(
        pool,
        item.id,
        user_id,
        checklist.checklist.version,
        ChecklistEventKind::Viewed,
    )
    .await?;
    Ok(())
}

/// A change of `kind` turns the self-help gate on or off for everyone, so
/// it's audited the same way checklist edits are.
pub async fn record_kind_change(
    pool: &Pool,
    actor: Uuid,
    before: &ServiceCatalogItem,
    after: &ServiceCatalogItem,
) -> Result<(), ApiError> {
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor),
            action: "catalog.kind.update".into(),
            entity_type: "service_catalog_item".into(),
            entity_id: Some(after.id.to_string()),
            metadata_json: Some(serde_json::json!({ "from": before.kind, "to": after.kind })),
        },
    )
    .await?;
    Ok(())
}

pub async fn record_checklist_change(
    pool: &Pool,
    actor: Uuid,
    service_id: Uuid,
    action: &str,
    checklist: &ChecklistWithItems,
) -> Result<(), ApiError> {
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor),
            action: action.into(),
            entity_type: "service_catalog_item".into(),
            entity_id: Some(service_id.to_string()),
            metadata_json: Some(serde_json::json!({
                "checklist_version": checklist.checklist.version,
                "items": checklist.items.len(),
                "bypasses": checklist.bypasses.len(),
                "active": checklist.checklist.active,
            })),
        },
    )
    .await?;
    Ok(())
}

pub const DEFAULT_REPORT_DAYS: i64 = 90;

pub async fn report(pool: &Pool, service_id: Uuid, days: i64) -> Result<ChecklistReport, ApiError> {
    let days = days.clamp(1, 3650);
    let since = chrono::Utc::now() - chrono::Duration::days(days);
    let counts = checklists::event_counts(pool, service_id, since).await?;
    Ok(ChecklistReport::from_counts(
        days,
        counts.viewers,
        counts.completions,
        counts.submissions,
        counts.bypasses,
        counts.deflected_viewers,
    ))
}

/// Rejects an admin-submitted checklist that couldn't be attested to
/// sensibly: blank labels, or bypass codes that aren't unique short slugs
/// (they appear in API payloads and ticket text).
pub fn validate_replacement(replacement: &ReplaceChecklist) -> Result<(), ApiError> {
    if replacement.items.iter().any(|i| i.label.trim().is_empty()) {
        return Err(ApiError::BadRequest(
            "every checklist item needs a label".into(),
        ));
    }
    let mut codes = HashSet::new();
    for bypass in &replacement.bypasses {
        validate_bypass(&bypass.label, &bypass.reason_code)?;
        if !codes.insert(bypass.reason_code.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "bypass reason code '{}' is used twice",
                bypass.reason_code
            )));
        }
    }
    Ok(())
}

pub fn validate_bypass(label: &str, reason_code: &str) -> Result<(), ApiError> {
    if label.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "every bypass option needs a label".into(),
        ));
    }
    let valid_code = !reason_code.is_empty()
        && reason_code.len() <= 64
        && reason_code
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid_code {
        return Err(ApiError::BadRequest(format!(
            "bypass reason code '{reason_code}' must be 1-64 lowercase letters, digits, '-' or '_'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use servcat_model::{ChecklistBypass, ChecklistItem, ServiceChecklist};

    fn item_id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn checklist(version: i32) -> ChecklistWithItems {
        let now = chrono::Utc::now();
        let checklist_id = Uuid::from_u128(100);
        let item = |n: u128, label: &str, required: bool| ChecklistItem {
            id: item_id(n),
            checklist_id,
            position: n as i32,
            label: label.into(),
            help_text: None,
            required,
        };
        ChecklistWithItems {
            checklist: ServiceChecklist {
                id: checklist_id,
                service_id: Uuid::from_u128(200),
                version,
                intro_text: None,
                active: true,
                created_at: now,
                updated_at: now,
            },
            items: vec![
                item(1, "Restarted", true),
                item(2, "Updated", true),
                item(3, "Optional extra", false),
            ],
            bypasses: vec![ChecklistBypass {
                id: Uuid::from_u128(300),
                checklist_id,
                label: "I lost my phone".into(),
                reason_code: "lost_device".into(),
            }],
        }
    }

    fn attest(version: Option<i32>, ids: &[u128], bypass: Option<&str>) -> SelfHelpAttestation {
        SelfHelpAttestation {
            checklist_version: version,
            checked_item_ids: ids.iter().map(|n| item_id(*n)).collect(),
            bypass_reason_code: bypass.map(str::to_string),
        }
    }

    fn catalog_item(kind: ServiceKind) -> ServiceCatalogItem {
        let now = chrono::Utc::now();
        ServiceCatalogItem {
            id: Uuid::from_u128(200),
            slug: None,
            seed_revision: 0,
            name: "Item".into(),
            description: None,
            summary: None,
            details_json: None,
            approval_label: None,
            target_value: None,
            target_unit: None,
            category: None,
            kind,
            icon: None,
            sort_order: 0,
            workflow_definition_id: Uuid::nil(),
            is_active: true,
            created_by: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn missing_attestation_is_rejected() {
        assert_eq!(evaluate(&checklist(2), None), Err(GateError::Missing));
        assert_eq!(
            evaluate(&checklist(2), Some(&attest(None, &[1, 2], None))),
            Err(GateError::Missing)
        );
    }

    #[test]
    fn stale_version_is_rejected_even_with_every_item_checked() {
        assert_eq!(
            evaluate(&checklist(2), Some(&attest(Some(1), &[1, 2, 3], None))),
            Err(GateError::StaleVersion { current: 2 })
        );
    }

    #[test]
    fn unchecked_required_items_are_named() {
        assert_eq!(
            evaluate(&checklist(2), Some(&attest(Some(2), &[1, 3], None))),
            Err(GateError::UncheckedItems(vec!["Updated".into()]))
        );
    }

    #[test]
    fn every_required_item_passes_and_records_each_items_state() {
        let (record, event) =
            evaluate(&checklist(2), Some(&attest(Some(2), &[2, 1, 999], None))).unwrap();
        assert_eq!(event, ChecklistEventKind::Submitted);
        assert_eq!(record.checklist_version, 2);
        assert_eq!(
            record
                .items
                .iter()
                .map(|i| (i.label.as_str(), i.checked))
                .collect::<Vec<_>>(),
            vec![
                ("Restarted", true),
                ("Updated", true),
                ("Optional extra", false)
            ]
        );
        assert!(record.bypass.is_none());
    }

    #[test]
    fn a_valid_bypass_passes_without_items_or_a_current_version() {
        let (record, event) =
            evaluate(&checklist(5), Some(&attest(None, &[], Some("lost_device")))).unwrap();
        assert_eq!(event, ChecklistEventKind::Bypassed);
        assert_eq!(record.bypass.unwrap().label, "I lost my phone");
    }

    #[test]
    fn an_unknown_bypass_is_rejected() {
        assert_eq!(
            evaluate(&checklist(2), Some(&attest(Some(2), &[1, 2], Some("nope")))),
            Err(GateError::UnknownBypass("nope".into()))
        );
    }

    #[test]
    fn only_active_non_empty_checklists_on_troubleshooting_items_gate() {
        let list = checklist(1);
        assert!(
            gating_checklist(&catalog_item(ServiceKind::Troubleshooting), Some(&list)).is_some()
        );
        assert!(gating_checklist(&catalog_item(ServiceKind::Request), Some(&list)).is_none());
        assert!(gating_checklist(&catalog_item(ServiceKind::Urgent), Some(&list)).is_none());
        assert!(gating_checklist(&catalog_item(ServiceKind::Troubleshooting), None).is_none());

        let mut inactive = checklist(1);
        inactive.checklist.active = false;
        assert!(
            gating_checklist(&catalog_item(ServiceKind::Troubleshooting), Some(&inactive))
                .is_none()
        );

        let mut empty = checklist(1);
        empty.items.clear();
        empty.bypasses.clear();
        assert!(
            gating_checklist(&catalog_item(ServiceKind::Troubleshooting), Some(&empty)).is_none()
        );
    }

    #[test]
    fn completeness_ignores_optional_items() {
        assert!(is_complete(&checklist(1), &[item_id(1), item_id(2)]));
        assert!(!is_complete(&checklist(1), &[item_id(1), item_id(3)]));
    }

    #[test]
    fn bypass_codes_must_be_slugs() {
        assert!(validate_bypass("Lost", "lost_device").is_ok());
        assert!(validate_bypass("Lost", "Lost Device").is_err());
        assert!(validate_bypass("", "lost").is_err());
    }
}
