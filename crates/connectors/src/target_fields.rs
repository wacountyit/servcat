//! The fields each ticketing system usually wants, to help whoever writes a
//! field mapping. A mapping isn't limited to these: sites add their own.

use serde::Serialize;
use servcat_model::TargetSystem;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TargetField {
    pub name: &'static str,
    pub help: &'static str,
    /// What to start with when it's added.
    pub template: &'static str,
    /// The ticket will be refused without it.
    pub required: bool,
}

const fn field(name: &'static str, help: &'static str, template: &'static str) -> TargetField {
    TargetField {
        name,
        help,
        template,
        required: false,
    }
}

const fn required(name: &'static str, help: &'static str, template: &'static str) -> TargetField {
    TargetField {
        name,
        help,
        template,
        required: true,
    }
}

const TITLE: &str = "{{ instance.catalog_item_name }} for {{ requester.display_name }}";
const FILLED_IN: &str =
    "The answers are added here by themselves. Only needed for text of your own.";

const JIRA: &[TargetField] = &[
    required("project.key", "The project's key, like ITHD", ""),
    required(
        "issuetype.name",
        "Must exist in that project, like Task",
        "Task",
    ),
    required("summary", "The issue's title", TITLE),
    field("description", FILLED_IN, "{{ ticket_body }}"),
    field(
        "priority.name",
        "Like Medium. The project must use priorities.",
        "Medium",
    ),
    field("labels", "Separated by commas, without spaces", ""),
    field("duedate", "Year first, like 2026-01-31", ""),
];

const GLPI: &[TargetField] = &[
    required("name", "The ticket's title", TITLE),
    field("content", FILLED_IN, "{{ ticket_body }}"),
    field("type", "1 is an incident, 2 a request", "2"),
    field("urgency", "1 (very low) to 5 (very high)", "3"),
    field("impact", "1 (very low) to 5 (very high)", "3"),
    field("itilcategories_id", "The category's number in GLPI", ""),
    field("entities_id", "The entity's number in GLPI", ""),
];

const FRESHSERVICE: &[TargetField] = &[
    required("email", "Who the ticket is from", "{{ requester.email }}"),
    required("subject", "The ticket's title", TITLE),
    required("status", "2 is open, 3 pending", "2"),
    required("priority", "1 low, 2 medium, 3 high, 4 urgent", "2"),
    field("description", FILLED_IN, "{{ ticket_body }}"),
    field("source", "2 is the portal", "2"),
    field("group_id", "The agent group's number in Freshservice", ""),
    field(
        "department_id",
        "The department's number in Freshservice",
        "",
    ),
    field("category", "Must match one in Freshservice exactly", ""),
    field(
        "workspace_id",
        "Only if you use more than one workspace",
        "",
    ),
];

const WEBHOOK: &[TargetField] = &[
    field("title", "Whatever your receiver calls it", TITLE),
    field("body", FILLED_IN, "{{ ticket_body }}"),
    field("requester_email", "", "{{ requester.email }}"),
    field(
        "request_id",
        "ServCat's id for the request",
        "{{ instance.id }}",
    ),
];

pub fn target_fields(target: TargetSystem) -> &'static [TargetField] {
    match target {
        TargetSystem::Jira => JIRA,
        TargetSystem::Glpi => GLPI,
        TargetSystem::Freshservice => FRESHSERVICE,
        TargetSystem::Webhook => WEBHOOK,
    }
}

/// The field holding a ticket's title, if the target has one.
pub fn title_field(target: TargetSystem) -> Option<&'static str> {
    match target {
        TargetSystem::Jira => Some("summary"),
        TargetSystem::Glpi => Some("name"),
        TargetSystem::Freshservice => Some("subject"),
        TargetSystem::Webhook => None,
    }
}
