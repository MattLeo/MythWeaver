//! Quests, promises and debts: everything the player still owes or is owed.

use anyhow::{bail, Result};
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

use super::memory::{self, NewFact};

pub const KINDS: [&str; 3] = ["quest", "promise", "debt"];
pub const STATUSES: [&str; 4] = ["open", "completed", "failed", "abandoned"];

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Quest {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub giver_npc_id: Option<String>,
    pub status: String,
    pub created_day: i64,
}

const COLUMNS: &str = "id, kind, title, description, giver_npc_id, status, created_day";

pub async fn open(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<Quest>> {
    Ok(sqlx::query_as::<_, Quest>(&format!(
        "SELECT {COLUMNS} FROM quests WHERE campaign_id = ? AND status = 'open' ORDER BY rowid"
    ))
    .bind(campaign_id).fetch_all(pool).await?)
}

pub async fn get(pool: &SqlitePool, campaign_id: &str, id: &str) -> Result<Option<Quest>> {
    Ok(sqlx::query_as::<_, Quest>(&format!(
        "SELECT {COLUMNS} FROM quests WHERE campaign_id = ? AND id = ?"
    ))
    .bind(campaign_id).bind(id).fetch_optional(pool).await?)
}

/// Opens a quest, or returns the open one that already has this title.
pub async fn create(
    pool: &SqlitePool, campaign_id: &str, kind: &str, title: &str, description: &str,
    giver_npc_id: Option<&str>, turn_id: Option<&str>, source: &str,
) -> Result<Quest> {
    let title = title.trim();
    if title.is_empty() {
        bail!("A quest needs a title");
    }
    if !KINDS.contains(&kind) {
        bail!("kind must be one of {}", KINDS.join(", "));
    }
    if let Some(existing) = open(pool, campaign_id).await?
        .into_iter().find(|q| q.title.eq_ignore_ascii_case(title))
    {
        return Ok(existing);
    }

    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO quests (id, campaign_id, kind, title, description, giver_npc_id, created_day)
         VALUES (?, ?, ?, ?, ?, ?,
                 COALESCE((SELECT current_day FROM campaign_time WHERE campaign_id = ?), 1))"
    )
    .bind(&id).bind(campaign_id).bind(kind).bind(title).bind(description).bind(giver_npc_id)
    .bind(campaign_id)
    .execute(pool).await?;

    let content = format!("New {kind}: {title}. {description}");
    let mut fact = NewFact::new(source, "quest", Some(&id), title, &content);
    fact.attribute = Some("status");
    fact.importance = 3;
    fact.turn_id = turn_id;
    memory::record(pool, campaign_id, fact).await?;

    get(pool, campaign_id, &id).await?.ok_or_else(|| anyhow::anyhow!("Quest not found after creation"))
}

/// Closes or reopens a quest. Returns whether its status changed.
pub async fn set_status(
    pool: &SqlitePool, campaign_id: &str, id: &str, status: &str, note: &str,
    turn_id: Option<&str>, source: &str,
) -> Result<bool> {
    if !STATUSES.contains(&status) {
        bail!("status must be one of {}", STATUSES.join(", "));
    }
    let Some(quest) = get(pool, campaign_id, id).await? else {
        bail!("No quest has the id '{id}'. Use an id from the scene packet.");
    };
    let changed = quest.status != status;
    if changed {
        sqlx::query("UPDATE quests SET status = ?, updated_at = datetime('now') WHERE id = ?")
            .bind(status).bind(id).execute(pool).await?;
    }
    if changed || !note.trim().is_empty() {
        let content = format!("The {} \"{}\" is {status}. {note}", quest.kind, quest.title);
        let mut fact = NewFact::new(source, "quest", Some(id), &quest.title, &content);
        fact.attribute = changed.then_some("status");
        fact.turn_id = turn_id;
        memory::record(pool, campaign_id, fact).await?;
    }
    Ok(changed)
}
