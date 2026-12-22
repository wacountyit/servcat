//! Who sees which services. Most are for everyone; a restricted one is only
//! for its audience, and for admins and agents, who look after them all.

use std::collections::{HashMap, HashSet};

use servcat_db::{
    Pool,
    repositories::{catalog, departments},
};
use servcat_model::{Department, ItemAudience, ServiceCatalogItem, User};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
};

/// The user's department and every one above it.
fn lineage(user: &User, all: &[Department]) -> HashSet<Uuid> {
    let parents: HashMap<Uuid, Option<Uuid>> =
        all.iter().map(|d| (d.id, d.parent_department_id)).collect();
    let mut found = HashSet::new();
    let mut next = user.department_id;
    while let Some(id) = next {
        if !found.insert(id) {
            break;
        }
        next = parents.get(&id).copied().flatten();
    }
    found
}

fn is_for(audience: &ItemAudience, user: &User, lineage: &HashSet<Uuid>) -> bool {
    audience.department_ids.iter().any(|d| lineage.contains(d))
        || audience.roles.iter().any(|r| user.has_role(*r))
}

/// Active services `user` may ask for.
pub async fn visible(pool: &Pool, user: &User) -> Result<Vec<ServiceCatalogItem>, ApiError> {
    let mut items = catalog::list(pool, false).await?;
    if user.is_staff() || items.iter().all(|i| !i.is_restricted) {
        return Ok(items);
    }
    let lineage = lineage(user, &departments::list(pool).await?);
    let audiences = catalog::audiences(pool).await?;
    items.retain(|i| {
        !i.is_restricted
            || audiences
                .get(&i.id)
                .is_some_and(|audience| is_for(audience, user, &lineage))
    });
    Ok(items)
}

pub async fn may_see(
    pool: &Pool,
    user: &User,
    item: &ServiceCatalogItem,
) -> Result<bool, ApiError> {
    if !item.is_restricted || user.is_staff() {
        return Ok(true);
    }
    let lineage = lineage(user, &departments::list(pool).await?);
    Ok(is_for(
        &catalog::audience(pool, item.id).await?,
        user,
        &lineage,
    ))
}

/// An active service, if `user` may ask for it. One they may not is
/// reported just like one that doesn't exist.
pub async fn active_item(
    pool: &Pool,
    user: &User,
    id: Uuid,
) -> Result<ServiceCatalogItem, ApiError> {
    if let Some(item) = catalog::get_by_id(pool, id).await?
        && item.is_active
        && may_see(pool, user, &item).await?
    {
        return Ok(item);
    }
    Err(ApiError::NotFound("service catalog item not found".into()))
}

/// `None` shows the service to everyone.
pub async fn set_audience(
    pool: &Pool,
    actor: &User,
    id: Uuid,
    audience: Option<ItemAudience>,
) -> Result<(), ApiError> {
    let item = catalog::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    let known = departments::list(pool).await?;
    let audience = audience.map(|mut a| {
        let mut seen = HashSet::new();
        a.department_ids.retain(|d| seen.insert(*d));
        let mut roles = Vec::new();
        a.roles.retain(|r| {
            let new = !roles.contains(r);
            roles.push(*r);
            new
        });
        a
    });
    if let Some(a) = &audience {
        if a.department_ids
            .iter()
            .any(|d| !known.iter().any(|k| k.id == *d))
        {
            return Err(ApiError::BadRequest("unknown department".into()));
        }
        if a.department_ids.is_empty() && a.roles.is_empty() {
            return Err(ApiError::BadRequest(
                "choose at least one department or role, or show it to everyone".into(),
            ));
        }
    }
    let describe = |restricted: bool, a: &ItemAudience| {
        let mut who: Vec<String> = a
            .department_ids
            .iter()
            .filter_map(|d| known.iter().find(|k| k.id == *d))
            .map(|d| d.name.clone())
            .chain(a.roles.iter().map(|r| format!("role: {}", r.label())))
            .collect();
        who.sort();
        serde_json::json!({ "visible_to": if restricted { who } else { vec!["everyone".into()] } })
    };
    let before = describe(item.is_restricted, &catalog::audience(pool, id).await?);
    let after = describe(audience.is_some(), &audience.clone().unwrap_or_default());
    catalog::set_audience(pool, id, audience.as_ref()).await?;
    audit_trail::record_change(
        pool,
        actor.id,
        "catalog.visibility.update",
        Entity::new("service_catalog_item", id, &item.name),
        &before,
        &after,
    )
    .await
}
