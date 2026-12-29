//! Turn records. Each player action is one row, so a retry resumes the turn.

use anyhow::Result;
use serde_json::Value;
use sqlx::SqlitePool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Turn {
    pub id: String,
    pub campaign_id: String,
    pub session_id: String,
    pub status: String,
    pub player_input: String,
    pub narrative: String,
    pub rolls_json: String,
    pub roll_json: Option<String>,
    pub paused_json: Option<String>,
    pub response_json: Option<String>,
}

const COLUMNS: &str = "id, campaign_id, session_id, status, player_input, narrative, rolls_json, \
                       roll_json, paused_json, response_json";

pub async fn get(pool: &SqlitePool, id: &str) -> Result<Option<Turn>> {
    Ok(sqlx::query_as::<_, Turn>(&format!("SELECT {COLUMNS} FROM turns WHERE id = ?"))
        .bind(id).fetch_optional(pool).await?)
}

/// The turn that is waiting for a dice roll, if there is one.
pub async fn awaiting_roll(pool: &SqlitePool, campaign_id: &str) -> Result<Option<Turn>> {
    Ok(sqlx::query_as::<_, Turn>(&format!(
        "SELECT {COLUMNS} FROM turns WHERE campaign_id = ? AND status = 'awaiting_roll'
         ORDER BY rowid DESC LIMIT 1"
    ))
    .bind(campaign_id).fetch_optional(pool).await?)
}

/// Opens a turn, or reopens one that failed or was cut off by a crash.
pub async fn open(pool: &SqlitePool, id: &str, campaign_id: &str, session_id: &str, input: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO turns (id, campaign_id, session_id, player_input) VALUES (?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET status = 'running', error = NULL, updated_at = datetime('now')"
    )
    .bind(id).bind(campaign_id).bind(session_id).bind(input)
    .execute(pool).await?;
    Ok(())
}

pub async fn pause(
    pool: &SqlitePool, id: &str, narrative: &str, rolls: &Value, roll: &Value, paused: &str, response: &Value,
) -> Result<()> {
    sqlx::query(
        "UPDATE turns SET status = 'awaiting_roll', narrative = ?, rolls_json = ?, roll_json = ?,
            paused_json = ?, response_json = ?, updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(narrative).bind(rolls.to_string()).bind(roll.to_string()).bind(paused).bind(response.to_string()).bind(id)
    .execute(pool).await?;
    Ok(())
}

pub async fn complete(pool: &SqlitePool, id: &str, narrative: &str, rolls: &Value, response: &Value) -> Result<()> {
    sqlx::query(
        "UPDATE turns SET status = 'completed', narrative = ?, rolls_json = ?, roll_json = NULL,
            paused_json = NULL, response_json = ?, error = NULL, updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(narrative).bind(rolls.to_string()).bind(response.to_string()).bind(id)
    .execute(pool).await?;
    Ok(())
}

pub async fn fail(pool: &SqlitePool, id: &str, error: &str) -> Result<()> {
    // A turn that still has a paused conversation can be resumed with the same
    // roll, so it goes back to waiting instead of starting over.
    sqlx::query(
        "UPDATE turns SET status = CASE WHEN paused_json IS NULL THEN 'failed' ELSE 'awaiting_roll' END,
            error = ?, updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(error).bind(id).execute(pool).await?;
    Ok(())
}

/// The player moved on without rolling.
pub async fn abandon_waiting(pool: &SqlitePool, campaign_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE turns SET status = 'abandoned', paused_json = NULL, updated_at = datetime('now')
         WHERE campaign_id = ? AND status = 'awaiting_roll'"
    )
    .bind(campaign_id).execute(pool).await?;
    Ok(())
}
