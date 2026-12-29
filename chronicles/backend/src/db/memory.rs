//! The fact log. Rows are only ever added; a changed fact marks the old row as
//! superseded, so the game still knows that the baron used to be an ally.

use anyhow::{bail, Result};
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::HashSet;

pub const SUBJECT_TYPES: [&str; 7] = ["npc", "location", "player", "item", "quest", "faction", "world"];

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Fact {
    pub id: i64,
    pub subject_type: String,
    pub subject_id: Option<String>,
    pub subject_name: String,
    pub content: String,
    pub importance: i64,
    pub known_to_player: bool,
    pub game_day: i64,
    pub superseded_by: Option<i64>,
}

const FACT_COLUMNS: &str = "id, subject_type, subject_id, subject_name, content, importance, \
                            known_to_player, game_day, superseded_by";

#[derive(Debug, Clone)]
pub struct NewFact<'a> {
    pub subject_type: &'a str,
    pub subject_id: Option<&'a str>,
    pub subject_name: &'a str,
    /// Set for things with one current value, such as "disposition". The new
    /// value then supersedes the old one by itself.
    pub attribute: Option<&'a str>,
    pub content: &'a str,
    pub importance: i64,
    pub known_to_player: bool,
    pub turn_id: Option<&'a str>,
    pub quote: Option<&'a str>,
    pub source: &'a str,
    pub supersedes: Option<i64>,
}

impl<'a> NewFact<'a> {
    pub fn new(
        source: &'a str, subject_type: &'a str, subject_id: Option<&'a str>,
        subject_name: &'a str, content: &'a str,
    ) -> Self {
        Self {
            subject_type, subject_id, subject_name, content, source,
            attribute: None, importance: 2, known_to_player: true,
            turn_id: None, quote: None, supersedes: None,
        }
    }
}

/// Adds a fact. Returns the existing row's id if the same current fact is
/// already recorded.
pub async fn record(pool: &SqlitePool, campaign_id: &str, fact: NewFact<'_>) -> Result<i64> {
    let content = fact.content.trim();
    if content.is_empty() {
        bail!("A fact needs some content");
    }

    let same: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM memory_events
         WHERE campaign_id = ? AND superseded_by IS NULL AND lower(content) = lower(?)
           AND (subject_id IS ? OR lower(subject_name) = lower(?))
         LIMIT 1"
    )
    .bind(campaign_id).bind(content).bind(fact.subject_id).bind(fact.subject_name)
    .fetch_optional(pool).await?;
    if let Some(id) = same {
        return Ok(id);
    }

    let mut replaced: Vec<i64> = fact.supersedes.into_iter().collect();
    if let (Some(attribute), Some(subject_id)) = (fact.attribute, fact.subject_id) {
        replaced.extend(sqlx::query_scalar::<_, i64>(
            "SELECT id FROM memory_events
             WHERE campaign_id = ? AND subject_id = ? AND attribute = ? AND superseded_by IS NULL"
        )
        .bind(campaign_id).bind(subject_id).bind(attribute)
        .fetch_all(pool).await?);
    }

    let id = sqlx::query(
        "INSERT INTO memory_events
            (campaign_id, subject_type, subject_id, subject_name, attribute, content,
             importance, known_to_player, game_day, turn_id, quote, source)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?,
                 COALESCE((SELECT current_day FROM campaign_time WHERE campaign_id = ?), 1),
                 ?, ?, ?)"
    )
    .bind(campaign_id).bind(fact.subject_type).bind(fact.subject_id).bind(fact.subject_name)
    .bind(fact.attribute).bind(content)
    .bind(fact.importance.clamp(1, 3)).bind(fact.known_to_player)
    .bind(campaign_id)
    .bind(fact.turn_id).bind(fact.quote).bind(fact.source)
    .execute(pool).await?
    .last_insert_rowid();

    for old in replaced {
        sqlx::query(
            "UPDATE memory_events SET superseded_by = ?
             WHERE id = ? AND campaign_id = ? AND superseded_by IS NULL"
        )
        .bind(id).bind(old).bind(campaign_id)
        .execute(pool).await?;
    }
    Ok(id)
}

/// Current facts about one subject: the most important first, then the newest.
pub async fn about(pool: &SqlitePool, campaign_id: &str, subject_id: &str, limit: i64) -> Result<Vec<Fact>> {
    Ok(sqlx::query_as::<_, Fact>(&format!(
        "SELECT {FACT_COLUMNS} FROM memory_events
         WHERE campaign_id = ? AND subject_id = ? AND superseded_by IS NULL
         ORDER BY importance DESC, id DESC LIMIT ?"
    ))
    .bind(campaign_id).bind(subject_id).bind(limit)
    .fetch_all(pool).await?)
}

/// Current facts that matter most, whoever they are about.
pub async fn most_important(pool: &SqlitePool, campaign_id: &str, limit: i64) -> Result<Vec<Fact>> {
    Ok(sqlx::query_as::<_, Fact>(&format!(
        "SELECT {FACT_COLUMNS} FROM memory_events
         WHERE campaign_id = ? AND superseded_by IS NULL AND importance = 3
         ORDER BY id DESC LIMIT ?"
    ))
    .bind(campaign_id).bind(limit)
    .fetch_all(pool).await?)
}

pub async fn get_current(pool: &SqlitePool, campaign_id: &str, id: i64) -> Result<Option<Fact>> {
    Ok(sqlx::query_as::<_, Fact>(&format!(
        "SELECT {FACT_COLUMNS} FROM memory_events
         WHERE campaign_id = ? AND id = ? AND superseded_by IS NULL"
    ))
    .bind(campaign_id).bind(id)
    .fetch_optional(pool).await?)
}

/// Full-text search, ranked by relevance, importance and age.
/// `include_old` also returns superseded facts, for questions about the past.
pub async fn search(
    pool: &SqlitePool, campaign_id: &str, text: &str, limit: usize, include_old: bool,
) -> Result<Vec<Fact>> {
    let Some(query) = fts_query(text) else { return Ok(vec![]) };

    #[derive(sqlx::FromRow)]
    struct Hit {
        #[sqlx(flatten)]
        fact: Fact,
        rank: f64,
    }
    let mut hits = sqlx::query_as::<_, Hit>(
        "SELECT m.id, m.subject_type, m.subject_id, m.subject_name, m.content, m.importance,
                m.known_to_player, m.game_day, m.superseded_by, bm25(memory_fts, 2.0, 1.0) AS rank
         FROM memory_fts JOIN memory_events m ON m.id = memory_fts.rowid
         WHERE memory_fts MATCH ? AND m.campaign_id = ? AND (? OR m.superseded_by IS NULL)
         ORDER BY rank LIMIT 60"
    )
    .bind(&query).bind(campaign_id).bind(include_old)
    .fetch_all(pool).await?;

    // bm25 is negative, and lower is better. In a small log its values are
    // tiny, so scale by the best hit before mixing in importance and age.
    let best = hits.iter().map(|h| -h.rank).fold(f64::MIN_POSITIVE, f64::max);
    let newest = hits.iter().map(|h| h.fact.game_day).max().unwrap_or(1);
    let score = |h: &Hit| {
        let age = (newest - h.fact.game_day) as f64;
        -h.rank / best + 0.15 * h.fact.importance as f64 - 0.2 * (age / (age + 30.0))
    };
    hits.sort_by(|a, b| score(b).total_cmp(&score(a)));
    Ok(hits.into_iter().take(limit).map(|h| h.fact).collect())
}

/// Turns player text into a safe FTS5 query: quoted words joined with OR.
fn fts_query(text: &str) -> Option<String> {
    const COMMON: [&str; 40] = [
        "the", "and", "you", "your", "his", "her", "him", "she", "they", "them", "their", "this",
        "that", "with", "from", "into", "for", "are", "was", "were", "will", "would", "have", "has",
        "what", "where", "when", "who", "how", "about", "then", "there", "ask", "say", "tell",
        "look", "walk", "want", "not", "but",
    ];
    let mut seen = HashSet::new();
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3 && !COMMON.contains(&w.as_str()))
        .filter(|w| seen.insert(w.clone()))
        .take(24)
        .map(|w| format!("\"{w}\""))
        .collect();
    (!words.is_empty()).then(|| words.join(" OR "))
}

// ─── Chapters ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Chapter {
    pub id: i64,
    pub headline: String,
    pub summary: String,
    pub last_message: i64,
}

pub async fn chapters(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<Chapter>> {
    Ok(sqlx::query_as::<_, Chapter>(
        "SELECT id, headline, summary, last_message FROM chapters WHERE campaign_id = ? ORDER BY id"
    )
    .bind(campaign_id)
    .fetch_all(pool).await?)
}

pub async fn add_chapter(
    pool: &SqlitePool, campaign_id: &str, session_id: &str,
    headline: &str, summary: &str, last_message: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO chapters (campaign_id, session_id, headline, summary, last_message)
         VALUES (?, ?, ?, ?, ?)"
    )
    .bind(campaign_id).bind(session_id).bind(headline).bind(summary).bind(last_message)
    .execute(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::fts_query;

    #[test]
    fn search_text_cannot_break_the_query() {
        assert_eq!(fts_query("the \"AND\" * NEAR( Mira's locket"),
            Some("\"near\" OR \"mira\" OR \"locket\"".into()));
        assert_eq!(fts_query("  ?! "), None);
    }
}
