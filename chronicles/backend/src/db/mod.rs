use anyhow::Result;
use sqlx::{SqlitePool, sqlite::{SqlitePoolOptions, SqliteConnectOptions}};
use std::str::FromStr;

pub mod campaign;
pub mod player;
pub mod world;
pub mod items;
pub mod companions;
pub mod combat;
pub mod tactical;
pub mod routines;
pub mod session;
pub mod time;
pub mod events;
pub mod fighter;
pub mod shop;
pub mod spells;
pub mod feats;

pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    std::fs::create_dir_all("data")?;

    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .busy_timeout(std::time::Duration::from_secs(10));
    if let Some(parent)=options.clone().get_filename().parent(){if !parent.as_os_str().is_empty(){std::fs::create_dir_all(parent)?;}}

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

    Ok(pool)
}

pub async fn run_migrations(pool: &SqlitePool) -> Result<()> {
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

    sqlx::query(include_str!("../../migrations/005_ai_turns.sql")).execute(pool).await?;
    sqlx::query(include_str!("../../migrations/006_ai_simulation.sql")).execute(pool).await?;
    // Track the new migration separately from the legacy idempotent GPT schemas.
    sqlx::query("CREATE TABLE IF NOT EXISTS gpt_schema_migrations(version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT (datetime('now')))").execute(pool).await?;
    for (version,migration) in [(7_i64,include_str!("../../migrations/007_story_framework.sql")),(8_i64,include_str!("../../migrations/008_precise_clock.sql")),(9_i64,include_str!("../../migrations/009_tactics_and_routines.sql"))] {
    let applied:i64=sqlx::query_scalar("SELECT COUNT(*) FROM gpt_schema_migrations WHERE version=?").bind(version).fetch_one(pool).await?;
    if applied==0 {
        let campaigns:i64=sqlx::query_scalar("SELECT COUNT(*) FROM campaigns").fetch_one(pool).await?;
        let file=(*pool.connect_options()).clone().get_filename().to_path_buf();
        if campaigns>0 && file.is_file(){
            let backup=format!("{}.before-gpt-v{}-{}.bak",file.display(),version,uuid::Uuid::new_v4());
            sqlx::query("VACUUM INTO ?").bind(&backup).execute(pool).await?;
            tracing::info!("Saved pre-v7 backup: {}",backup);
        }
        let mut tx=pool.begin().await?;
        sqlx::query(migration).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO gpt_schema_migrations(version) VALUES(?)").bind(version).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    }
    tracing::info!("Database migrations complete");
    Ok(())
}