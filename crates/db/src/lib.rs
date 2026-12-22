mod error;
pub mod lock;
pub mod repositories;

pub use error::DbError;
pub use sqlx::MySqlPool as Pool;

/// Every migration in `../../migrations`, embedded at build time. Public so
/// tests can apply them selectively (e.g. to check data survives one).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");

/// Opens the connection pool and runs any pending migrations embedded at
/// build time from `../../migrations` (relative to this crate). Call once at
/// server startup.
pub async fn connect_and_migrate(database_url: &str) -> Result<Pool, DbError> {
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(10)
        .connect(database_url)
        .await?;

    MIGRATOR.run(&pool).await?;

    Ok(pool)
}

/// Whether the database answers and has every migration this build needs.
pub async fn migrations_applied(pool: &Pool) -> Result<bool, DbError> {
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = TRUE")
            .fetch_all(pool)
            .await?;
    Ok(MIGRATOR
        .iter()
        .filter(|m| m.migration_type.is_up_migration())
        .all(|m| applied.contains(&m.version)))
}

/// `text` with LIKE's wildcards made literal.
fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
