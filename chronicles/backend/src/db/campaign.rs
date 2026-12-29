use anyhow::Result;
use sqlx::SqlitePool;
use uuid::Uuid;
use crate::models::*;

// ─── Campaign ─────────────────────────────────────────────────────────────────

pub async fn create_campaign(pool: &SqlitePool, name: &str) -> Result<Campaign> {
    let id = Uuid::new_v4().to_string();
    
    sqlx::query(
        "INSERT INTO campaigns (id, name) VALUES (?, ?)"
    )
    .bind(&id)
    .bind(name)
    .execute(pool)
    .await?;

    Ok(Campaign {
        id,
        name: name.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    })
}

pub async fn get_campaign(pool: &SqlitePool, id: &str) -> Result<Option<Campaign>> {
    let campaign = sqlx::query_as::<_, Campaign>(
        "SELECT * FROM campaigns WHERE id = ?"
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;

    Ok(campaign)
}

pub async fn list_campaigns(pool: &SqlitePool) -> Result<Vec<Campaign>> {
    Ok(sqlx::query_as::<_, Campaign>(
        "SELECT * FROM campaigns ORDER BY updated_at DESC"
    )
    .fetch_all(pool)
    .await?)
}

/// Notes from before the fact log existed. Read only: new facts go to `memory`.
pub async fn get_story_journal(pool:&SqlitePool, campaign_id: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT story_journal FROM campaigns WHERE id = ?"
    )
    .bind(campaign_id)
    .fetch_optional(pool)
    .await?
    .flatten())
}

// ─── Session ──────────────────────────────────────────────────────────────────

pub async fn create_session(pool: &SqlitePool, campaign_id: &str) -> Result<Session> {
    // Mark any existing active sessions as inactive
    sqlx::query(
        "UPDATE sessions SET is_active = 0 WHERE campaign_id = ? AND is_active = 1"
    )
    .bind(campaign_id)
    .execute(pool)
    .await?;

    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO sessions (id, campaign_id) VALUES (?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .execute(pool)
    .await?;

    Ok(Session {
        id,
        campaign_id: campaign_id.to_string(),
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        is_active: true,
    })
}

pub async fn end_session(pool: &SqlitePool, session_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE sessions SET is_active = 0, ended_at = datetime('now') WHERE id = ?"
    )
    .bind(session_id)
    .execute(pool)
    .await?;

    Ok(())
}

pub async fn get_active_session(pool: &SqlitePool, campaign_id: &str) -> Result<Option<Session>> {
    let session = sqlx::query_as::<_, Session>(
        "SELECT * FROM sessions WHERE campaign_id = ? AND is_active = 1 ORDER BY started_at DESC LIMIT 1"
    )
    .bind(campaign_id)
    .fetch_optional(pool)
    .await?;

    Ok(session)
}

// ─── Messages ─────────────────────────────────────────────────────────────────

pub async fn save_message(
    pool: &SqlitePool,
    session_id: &str,
    campaign_id: &str,
    role: &str,
    content: &str,
    tool_calls: Option<&str>,
) -> Result<Message> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO messages (id, session_id, campaign_id, role, content, tool_calls)
         VALUES (?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(session_id)
    .bind(campaign_id)
    .bind(role)
    .bind(content)
    .bind(tool_calls)
    .execute(pool)
    .await?;

    Ok(Message {
        id,
        session_id: session_id.to_string(),
        campaign_id: campaign_id.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: tool_calls.map(|s| s.to_string()),
        created_at: chrono::Utc::now().to_rfc3339(),
    })
}

pub async fn get_session_messages(pool: &SqlitePool, session_id: &str) -> Result<Vec<Message>> {
    let messages = sqlx::query_as::<_, Message>(
        "SELECT * FROM messages WHERE session_id = ? ORDER BY rowid ASC"
    )
    .bind(session_id)
    .fetch_all(pool)
    .await?;

    Ok(messages)
}

/// A message with its position in the save. Timestamps only have whole seconds,
/// so messages are always ordered by position.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Line {
    pub position: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
}

/// Story messages after a position, oldest first, across every session.
pub async fn story_after(pool: &SqlitePool, campaign_id: &str, position: i64) -> Result<Vec<Line>> {
    Ok(sqlx::query_as::<_, Line>(
        "SELECT rowid AS position, session_id, role, content FROM messages
         WHERE campaign_id = ? AND rowid > ? AND role IN ('user', 'assistant') ORDER BY rowid"
    )
    .bind(campaign_id)
    .bind(position)
    .fetch_all(pool)
    .await?)
}

pub async fn count_story(pool: &SqlitePool, campaign_id: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE campaign_id = ? AND role IN ('user', 'assistant')"
    )
    .bind(campaign_id)
    .fetch_one(pool)
    .await?)
}

/// Story messages after skipping the first few, oldest first.
pub async fn story_from(pool: &SqlitePool, campaign_id: &str, skip: i64) -> Result<Vec<Line>> {
    Ok(sqlx::query_as::<_, Line>(
        "SELECT rowid AS position, session_id, role, content FROM messages
         WHERE campaign_id = ? AND role IN ('user', 'assistant') ORDER BY rowid LIMIT -1 OFFSET ?"
    )
    .bind(campaign_id)
    .bind(skip)
    .fetch_all(pool)
    .await?)
}

/// Deletes a campaign and everything that belongs to it, or nothing at all.
pub async fn delete_campaign(pool: &SqlitePool, campaign_id: &str) -> Result<()> {
    // Read the tables from the schema, so a new one can never be forgotten.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c
         WHERE m.type = 'table' AND c.name = 'campaign_id'"
    )
    .fetch_all(pool)
    .await?;

    let mut tx = pool.begin().await?;
    // Rows refer to each other in both directions, so check that at the end.
    sqlx::query("PRAGMA defer_foreign_keys = ON").execute(&mut *tx).await?;
    for table in tables {
        sqlx::query(&format!("DELETE FROM \"{table}\" WHERE campaign_id = ?"))
            .bind(campaign_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM campaigns WHERE id = ?").bind(campaign_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

// ─── Player Notes ─────────────────────────────────────────────────────────────

pub async fn get_player_notes(pool: &SqlitePool, campaign_id: &str) -> Result<String> {
    let notes: Option<String> = sqlx::query_scalar(
        "SELECT player_notes FROM campaigns WHERE id = ?"
    )
    .bind(campaign_id)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(notes.unwrap_or_default())
}

pub async fn update_player_notes(pool: &SqlitePool, campaign_id: &str, notes: &str) -> Result<()> {
    sqlx::query(
        "UPDATE campaigns SET player_notes = ?, updated_at = datetime('now') WHERE id = ?"
    )
    .bind(notes)
    .bind(campaign_id)
    .execute(pool)
    .await?;
    Ok(())
}