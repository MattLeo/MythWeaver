use anyhow::{Context, Result};
use sqlx::{SqlitePool, sqlite::{SqlitePoolOptions, SqliteConnectOptions}};
use std::str::FromStr;
use std::time::Duration;

pub mod campaign;
pub mod player;
pub mod world;
pub mod items;
pub mod companions;
pub mod combat;
pub mod session;
pub mod time;
pub mod events;
pub mod fighter;
pub mod shop;
pub mod spells;
pub mod feats;
pub mod jobs;
pub mod memory;
pub mod quests;
pub mod turns;
pub mod actions;
pub mod consequences;

/// Schema changes made after the first release, applied in order, once each.
/// To change the schema, add a file and a line here. Never edit an old file:
/// saves that already ran it will not run it again.
const MIGRATIONS: &[(i64, &str)] = &[
    (5, include_str!("../../migrations/005_turns_memory_consequences.sql")),
];

pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        // A turn holds the write lock while the storyteller finishes, so other
        // writers wait for it instead of failing.
        .busy_timeout(Duration::from_secs(180));

    if let Some(dir) = options.clone().get_filename().parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }

    Ok(SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?)
}

/// A transaction that can be handed to any function taking `&SqlitePool`.
///
/// It is a pool of exactly one connection with a transaction open on it, so
/// everything run through `pool()` commits together or not at all. Dropping it
/// without `commit` closes the connection, and SQLite rolls the work back.
/// Never call `begin()` on `pool()`, and never write through the main pool
/// while one of these is open in the same task: both would wait forever.
pub struct Tx {
    pool: SqlitePool,
    open: bool,
}

impl Tx {
    /// Connects without taking the write lock. Call `begin` before writing.
    pub async fn idle(main: &SqlitePool) -> Result<Self> {
        let options = (*main.connect_options()).clone();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .test_before_acquire(false)
            .connect_with(options)
            .await?;
        Ok(Self { pool, open: false })
    }

    pub async fn start(main: &SqlitePool) -> Result<Self> {
        let mut tx = Self::idle(main).await?;
        tx.begin().await?;
        Ok(tx)
    }

    /// Takes the write lock. Does nothing if it is already held.
    pub async fn begin(&mut self) -> Result<()> {
        if !self.open {
            sqlx::query("BEGIN IMMEDIATE").execute(&self.pool).await?;
            self.open = true;
        }
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn commit(mut self) -> Result<()> {
        if self.open {
            sqlx::query("COMMIT").execute(&self.pool).await?;
            self.open = false;
        }
        self.pool.close().await;
        Ok(())
    }

    pub async fn rollback(mut self) -> Result<()> {
        if self.open {
            sqlx::query("ROLLBACK").execute(&self.pool).await?;
            self.open = false;
        }
        self.pool.close().await;
        Ok(())
    }
}

pub async fn run_migrations(pool: &SqlitePool) -> Result<()> {
    baseline(pool).await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"
    ).execute(pool).await?;

    let current: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM schema_migrations")
        .fetch_one(pool).await?;
    let pending: Vec<_> = MIGRATIONS.iter().filter(|(v, _)| *v > current).collect();
    if pending.is_empty() {
        return Ok(());
    }

    backup_saves(pool, current).await?;

    for (version, sql) in pending {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(sql).execute(&mut *tx).await
            .with_context(|| format!("Migration {version} failed; the save was not changed"))?;
        sqlx::query("INSERT INTO schema_migrations (version) VALUES (?)")
            .bind(version)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        tracing::info!("Applied database migration {}", version);
    }
    Ok(())
}

/// Copies the save next to itself before changing its schema.
async fn backup_saves(pool: &SqlitePool, version: i64) -> Result<()> {
    let campaigns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM campaigns").fetch_one(pool).await?;
    let file = (*pool.connect_options()).clone().get_filename().to_path_buf();
    if campaigns == 0 || !file.exists() {
        return Ok(());
    }
    let backup = format!("{}.before-upgrade-v{}", file.display(), version);
    if std::path::Path::new(&backup).exists() {
        return Ok(());
    }
    sqlx::query("VACUUM INTO ?").bind(&backup).execute(pool).await
        .context("Could not back up the save before upgrading it")?;
    tracing::info!("Backed up the save to {}", backup);
    Ok(())
}

/// The first release's schema and seed data. Safe to run on every start.
async fn baseline(pool: &SqlitePool) -> Result<()> {
    let initial_sql = include_str!("../../migrations/001_initial_schema.sql");

    sqlx::query(initial_sql)
        .execute(pool)
        .await
        .map_err(|e| anyhow::anyhow!("Migration error: {}", e))?;

    let spells_sql = include_str!("../../migrations/002_spells_seed.sql");
    let class_lists = include_str!("../../migrations/004_spells_class_lists.sql");
    let spell_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spells")
        .fetch_one(pool)
        .await
        .unwrap_or(0);

    if spell_count == 0 {
        sqlx::query(spells_sql)
            .execute(pool)
            .await
            .map_err(|e| anyhow::anyhow!("Migration error: {}", e))?;

        sqlx::query(class_lists)
            .execute(pool)
            .await
            .map_err(|e| anyhow::anyhow!("Migration error: {}", e))?;
    }

    let feats_sql = include_str!("../../migrations/003_feats_seed.sql");
    let feat_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM feats")
        .fetch_one(pool)
        .await
        .unwrap_or(0);

    if feat_count == 0 {
        sqlx::query(feats_sql)
            .execute(pool)
            .await
            .map_err(|e| anyhow::anyhow!("Migration error: {}", e))?;
    }

    Ok(())
}
