//! Shared domain types for ServCat, used by the db, workflow-engine,
//! connectors, approvals and server crates. Keeping these in one place means
//! the on-disk (JSON/SQL) shape and the in-memory shape never drift apart.

mod approval;
mod approval_chain;
mod audit;
mod catalog;
mod checklist;
mod department;
mod directory;
mod event;
mod instance;
mod org_settings;
mod retention;
mod sql_enum;
mod target_time;
mod ticket;
mod user;
mod workflow;

pub use approval::*;
pub use approval_chain::*;
pub use audit::*;
pub use catalog::*;
pub use checklist::*;
pub use department::*;
pub use directory::*;
pub use event::*;
pub use instance::*;
pub use org_settings::*;
pub use retention::*;
pub use target_time::*;
pub use ticket::*;
pub use user::*;
pub use workflow::*;

pub type Id = uuid::Uuid;
pub type Timestamp = chrono::DateTime<chrono::Utc>;
