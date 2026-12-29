use anyhow::Result;
use sqlx::{SqlitePool, sqlite::{SqlitePoolOptions, SqliteConnectOptions}};
use std::str::FromStr;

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

pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    std::fs::create_dir_all("data")?;

    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true);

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
    tracing::info!("Database migrations complete");
    Ok(())
}