//! Working out what a sync would change, without changing anything.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use servcat_model::{Department, DirectoryDepartmentMapping, Role, User};
use uuid::Uuid;

use super::graph::Person;

/// A few leavers are normal. More than this and more than a tenth of
/// everyone is more likely a mistake in Entra ID, or in ServCat's settings.
const FEW: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Accounts for managers who've never signed in, so that approvals have
    /// somewhere to go.
    pub create: Vec<NewAccount>,
    pub update: Vec<Update>,
    pub deactivate: Vec<Departure>,
    pub reactivate: Vec<Account>,
    /// What needs a person to look at it.
    pub exceptions: Vec<Exception>,
    /// Entra ID's department names, and how many enabled people are in each.
    pub departments: BTreeMap<String, usize>,
    /// Active ServCat accounts found in Entra ID, and the rest.
    pub matched: usize,
    pub unmatched: usize,
    /// How many of `matched` have a manager in Entra ID.
    pub with_manager: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub user_id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    pub directory_id: String,
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// `None` for one of `Plan::create`.
    pub user_id: Option<Uuid>,
    pub directory_id: String,
    pub name: String,
    pub department: Option<DepartmentChange>,
    pub manager: Option<ManagerChange>,
    pub job_title: Option<TitleChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepartmentChange {
    pub from: Option<String>,
    pub to: String,
    pub department_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerChange {
    pub from: Option<String>,
    pub to: String,
    /// `None` if the manager is one of `Plan::create`.
    pub user_id: Option<Uuid>,
    pub directory_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleChange {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Departure {
    pub user_id: Uuid,
    pub name: String,
    pub reason: DepartureReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepartureReason {
    Disabled,
    Deleted,
}

impl DepartureReason {
    pub fn label(&self) -> &'static str {
        match self {
            DepartureReason::Disabled => "disabled in Entra ID",
            DepartureReason::Deleted => "no longer in Entra ID",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exception {
    /// For API clients: `no_department`, `unknown_department`, `no_manager`,
    /// `manager_unavailable`, `managers_unreadable`, `kept_active` or
    /// `email_taken`.
    pub code: String,
    pub detail: String,
}

fn exception(code: &str, detail: String) -> Exception {
    Exception {
        code: code.into(),
        detail,
    }
}

impl Plan {
    pub fn changes(&self) -> usize {
        self.create.len() + self.update.len() + self.deactivate.len() + self.reactivate.len()
    }

    /// Whether applying either would do the same thing.
    pub fn same_changes(&self, other: &Plan) -> bool {
        self.create == other.create
            && self.update == other.update
            && self.deactivate == other.deactivate
            && self.reactivate == other.reactivate
    }

    pub fn deactivates_too_many(&self) -> bool {
        self.deactivate.len() > FEW.max(self.matched / 10)
    }
}

pub struct Inputs<'a> {
    pub people: &'a [Person],
    /// False if Microsoft wouldn't say who anyone's manager is.
    pub managers_read: bool,
    pub users: &'a [User],
    pub departments: &'a [Department],
    pub mappings: &'a [DirectoryDepartmentMapping],
    /// Linked accounts whose person has been confirmed deleted.
    pub gone: &'a HashSet<Uuid>,
}

enum InDirectory<'a> {
    Existing(&'a User),
    New,
}

fn person_by_user<'a>(people: &'a [Person]) -> impl Fn(&User) -> Option<&'a Person> {
    let mut by_id = HashMap::new();
    let mut by_email = HashMap::new();
    for person in people {
        by_id.insert(person.id.as_str(), person);
        if let Some(name) = &person.sign_in_name {
            by_email.entry(name.to_lowercase()).or_insert(person);
        }
    }
    // An address is a surer sign than a sign-in name.
    for person in people {
        if let Some(email) = &person.email {
            by_email.insert(email.to_lowercase(), person);
        }
    }
    move |user| match &user.external_idp_subject {
        Some(id) => by_id.get(id.to_lowercase().as_str()).copied(),
        None => by_email.get(&user.email.to_lowercase()).copied(),
    }
}

/// Active linked accounts that `people` doesn't include.
pub fn missing<'a>(people: &[Person], users: &'a [User]) -> Vec<&'a User> {
    let ids: HashSet<&str> = people.iter().map(|p| p.id.as_str()).collect();
    users
        .iter()
        .filter(|u| u.is_active)
        .filter(|u| {
            u.external_idp_subject
                .as_ref()
                .is_some_and(|id| !ids.contains(id.to_lowercase().as_str()))
        })
        .collect()
}

/// `only`: work out just this account (and its manager, if they need one).
pub fn plan(inputs: &Inputs<'_>, only: Option<Uuid>) -> Plan {
    let mut plan = Plan::default();
    let person_of = person_by_user(inputs.people);
    let people: HashMap<&str, &Person> = inputs.people.iter().map(|p| (p.id.as_str(), p)).collect();
    let user_names: HashMap<Uuid, &str> = inputs
        .users
        .iter()
        .map(|u| (u.id, u.display_name.as_str()))
        .collect();
    let emails: HashSet<String> = inputs
        .users
        .iter()
        .map(|u| u.email.to_lowercase())
        .collect();

    let mut accounts: HashMap<&str, &User> = HashMap::new();
    for linked in [false, true] {
        for user in inputs.users {
            if user.external_idp_subject.is_some() == linked
                && let Some(person) = person_of(user)
            {
                accounts.insert(&person.id, user);
            }
        }
    }

    for person in inputs.people.iter().filter(|p| p.enabled) {
        if let Some(name) = &person.department {
            // However it's capitalized, it's one department.
            let same = plan
                .departments
                .keys()
                .find(|k| k.to_lowercase() == name.to_lowercase())
                .cloned();
            *plan
                .departments
                .entry(same.unwrap_or_else(|| name.clone()))
                .or_default() += 1;
        }
    }

    let mut queue: VecDeque<(InDirectory, &Person)> = VecDeque::new();
    let mut admins = inputs
        .users
        .iter()
        .filter(|u| u.is_active && u.is_admin())
        .count();
    for user in inputs.users {
        if only.is_some_and(|id| id != user.id) {
            continue;
        }
        let person = person_of(user);
        if !user.is_active {
            if user.directory_deactivated
                && let Some(person) = person.filter(|p| p.enabled)
            {
                plan.reactivate.push(Account {
                    user_id: user.id,
                    name: user.display_name.clone(),
                });
                queue.push_back((InDirectory::Existing(user), person));
            }
            continue;
        }
        let gone = match person {
            Some(person) if person.enabled => {
                plan.matched += 1;
                plan.with_manager += usize::from(person.manager_id.is_some());
                queue.push_back((InDirectory::Existing(user), person));
                continue;
            }
            Some(_) => DepartureReason::Disabled,
            None if inputs.gone.contains(&user.id) => DepartureReason::Deleted,
            None => {
                plan.unmatched += 1;
                continue;
            }
        };
        plan.matched += 1;
        let kept = if user.break_glass {
            Some("it's an emergency account")
        } else if user.is_admin() && admins == 1 {
            Some("it's the only admin left")
        } else {
            None
        };
        if let Some(why) = kept {
            plan.exceptions.push(exception(
                "kept_active",
                format!(
                    "{} is {}, but the account was left active because {why}",
                    user.display_name,
                    gone.label()
                ),
            ));
            continue;
        }
        admins -= usize::from(user.has_role(Role::Admin));
        plan.deactivate.push(Departure {
            user_id: user.id,
            name: user.display_name.clone(),
            reason: gone,
        });
    }

    let mut unknown_departments: BTreeMap<String, usize> = BTreeMap::new();
    let mut creating: HashSet<&str> = HashSet::new();
    while let Some((account, person)) = queue.pop_front() {
        let user = match account {
            InDirectory::Existing(user) => Some(user),
            InDirectory::New => None,
        };
        let name = user.map_or(&person.name, |u| &u.display_name);
        let mut update = Update {
            user_id: user.map(|u| u.id),
            directory_id: person.id.clone(),
            name: name.clone(),
            department: None,
            manager: None,
            job_title: None,
        };

        let current = user.and_then(|u| u.department_id);
        match &person.department {
            Some(theirs) => match department(theirs, inputs) {
                Some(Some(found)) if current != Some(found.id) => {
                    update.department = Some(DepartmentChange {
                        from: inputs
                            .departments
                            .iter()
                            .find(|d| Some(d.id) == current)
                            .map(|d| d.name.clone()),
                        to: found.name.clone(),
                        department_id: found.id,
                    });
                }
                Some(_) => {}
                None => *unknown_departments.entry(theirs.clone()).or_default() += 1,
            },
            None if current.is_none() => plan.exceptions.push(exception(
                "no_department",
                format!("{name} has no department in Entra ID"),
            )),
            None => {}
        }

        let current = user.and_then(|u| u.manager_user_id);
        match &person.manager_id {
            Some(id) if *id != person.id => {
                let manager = people.get(id.as_str()).copied().filter(|m| m.enabled);
                let account = accounts.get(id.as_str()).copied();
                match (manager, account) {
                    (Some(_), Some(account)) => {
                        if current != Some(account.id) {
                            update.manager = Some(ManagerChange {
                                from: current.and_then(|id| Some(user_names.get(&id)?.to_string())),
                                to: account.display_name.clone(),
                                user_id: Some(account.id),
                                directory_id: id.clone(),
                            });
                        }
                    }
                    (Some(manager), None) => {
                        let email = manager.email.clone().unwrap_or_default();
                        let known = creating.contains(manager.id.as_str());
                        if !known && (email.is_empty() || emails.contains(&email.to_lowercase())) {
                            plan.exceptions.push(exception(
                                "email_taken",
                                format!(
                                    "{name}'s manager, {}, can't be given an account: {}",
                                    manager.name,
                                    if email.is_empty() {
                                        "they have no email address".into()
                                    } else {
                                        format!("{email} belongs to a different Microsoft account")
                                    }
                                ),
                            ));
                        } else {
                            if creating.insert(&manager.id) {
                                plan.create.push(NewAccount {
                                    directory_id: manager.id.clone(),
                                    name: manager.name.clone(),
                                    email,
                                });
                                queue.push_back((InDirectory::New, manager));
                            }
                            update.manager = Some(ManagerChange {
                                from: current.and_then(|id| Some(user_names.get(&id)?.to_string())),
                                to: manager.name.clone(),
                                user_id: None,
                                directory_id: id.clone(),
                            });
                        }
                    }
                    (None, _) => plan.exceptions.push(exception(
                        "manager_unavailable",
                        match people.get(id.as_str()) {
                            Some(manager) => format!(
                                "{name}'s manager in Entra ID, {}, is disabled there",
                                manager.name
                            ),
                            None => format!("{name}'s manager in Entra ID isn't a user there"),
                        },
                    )),
                }
            }
            _ if current.is_none() && inputs.managers_read => plan.exceptions.push(exception(
                "no_manager",
                format!("{name} has no manager in Entra ID"),
            )),
            _ => {}
        }

        let current = user.and_then(|u| u.job_title.clone());
        if current != person.job_title {
            update.job_title = Some(TitleChange {
                from: current,
                to: person.job_title.clone(),
            });
        }
        if update.department.is_some() || update.manager.is_some() || update.job_title.is_some() {
            plan.update.push(update);
        }
    }

    for (name, people) in unknown_departments {
        plan.exceptions.push(exception(
            "unknown_department",
            format!(
                "\"{name}\" in Entra ID isn't matched to a ServCat department ({people} {})",
                if people == 1 { "person" } else { "people" }
            ),
        ));
    }
    if !inputs.managers_read {
        plan.exceptions.insert(
            0,
            exception(
                "managers_unreadable",
                "Microsoft wouldn't let ServCat read who anyone's manager is, so managers were \
                 left as they are. Try adding the Directory.Read.All application permission"
                    .into(),
            ),
        );
    }
    plan
}

/// The ServCat department for Entra ID's `name`: `None` if there isn't one,
/// `Some(None)` if there isn't meant to be.
fn department<'a>(name: &str, inputs: &Inputs<'a>) -> Option<Option<&'a Department>> {
    let name = name.to_lowercase();
    if let Some(mapping) = inputs
        .mappings
        .iter()
        .find(|m| m.directory_name.to_lowercase() == name)
    {
        return Some(
            mapping
                .department_id
                .and_then(|id| inputs.departments.iter().find(|d| d.id == id)),
        );
    }
    inputs
        .departments
        .iter()
        .find(|d| d.name.trim().to_lowercase() == name)
        .map(Some)
}
