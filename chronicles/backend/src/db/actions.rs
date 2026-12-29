//! Significant actions. A model only labels what happened; the points below
//! decide whether it matters. Every score is stored, including low ones, so the
//! numbers can be tuned after playtests.

use anyhow::Result;
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{jobs, time, world};

// ─── Tuning ───────────────────────────────────────────────────────────────────

/// Event types and their base points. The chronicler picks from this list.
pub const EVENT_TYPES: [(&str, i64, &str); 9] = [
    ("killing", 5, "the player killed someone, who is now dead"),
    ("assault", 3, "the player physically attacked someone who is still alive"),
    ("theft", 3, "the player took something that belongs to someone else"),
    ("broken_promise", 3, "the player broke a promise or betrayed someone"),
    ("destruction", 3, "the player damaged or destroyed property"),
    ("threat", 2, "the player seriously threatened or blackmailed someone"),
    ("heroic_deed", 5, "the player saved or greatly helped someone at real risk or cost"),
    ("quest_completed", 5, "the player finished a quest"),
    ("crime_discovered", 3, "someone learned of an earlier secret crime of the player's"),
];
/// Events at or above this go to the consequence engine.
const THRESHOLD: i64 = 5;
/// Small acts in one town that add up to this also go to the engine.
const REPUTATION_THRESHOLD: f64 = 10.0;
/// Days for an act to lose half its weight in that running total.
const REPUTATION_HALF_LIFE_DAYS: f64 = 7.0;
const IMPORTANT_TARGET: i64 = 2;
const INNOCENT_TARGET: i64 = 2;
const PROVOKED: i64 = -4;
const WITNESSED: i64 = 2;
const ACCIDENT: i64 = -2;
const FAILED_ATTEMPT: i64 = -2;

const CRIMES: [&str; 6] = ["killing", "assault", "theft", "broken_promise", "destruction", "threat"];

// ─── Types ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ActionEvent {
    pub id: String,
    pub campaign_id: String,
    pub turn_id: Option<String>,
    pub event_type: String,
    pub target_npc_id: Option<String>,
    pub target_name: Option<String>,
    pub location_id: Option<String>,
    pub deliberate: bool,
    pub succeeded: bool,
    pub witnessed: bool,
    pub provoked: bool,
    pub was_hostile: bool,
    pub scale: i64,
    pub description: String,
    pub quote: Option<String>,
    pub score: Option<i64>,
    pub score_detail: Option<String>,
    pub status: String,
    pub game_step: i64,
}

#[derive(Debug, Default)]
pub struct NewAction<'a> {
    pub event_type: &'a str,
    pub target_npc_id: Option<&'a str>,
    pub target_name: Option<&'a str>,
    pub deliberate: bool,
    pub succeeded: bool,
    pub witnessed: bool,
    pub provoked: bool,
    pub was_hostile: bool,
    pub scale: i64,
    pub description: &'a str,
    pub quote: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub source: &'a str,
}

// ─── Recording ────────────────────────────────────────────────────────────────

/// Saves an action. If code or the chronicler already recorded the same one,
/// that row is filled in instead of adding a second.
pub async fn record(pool: &SqlitePool, campaign_id: &str, a: NewAction<'_>) -> Result<ActionEvent> {
    let step = time::now_step(pool, campaign_id).await?;

    if a.event_type == "crime_discovered" {
        if let Some(old) = expose_crime(pool, campaign_id, a.target_npc_id).await? {
            return Ok(old);
        }
    }

    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM action_events
         WHERE campaign_id = ?1 AND event_type = ?2 AND game_step >= ?3
           AND ((target_npc_id IS NOT NULL AND target_npc_id = ?4 AND (event_type = 'killing' OR turn_id IS ?5))
                OR (turn_id IS NOT NULL AND turn_id = ?5 AND (target_npc_id IS NULL OR ?4 IS NULL)))
         ORDER BY rowid DESC LIMIT 1"
    )
    .bind(campaign_id).bind(a.event_type).bind(step - 16).bind(a.target_npc_id).bind(a.turn_id)
    .fetch_optional(pool).await?;

    if let Some(id) = existing {
        sqlx::query(
            "UPDATE action_events SET
                target_npc_id = COALESCE(target_npc_id, ?),
                target_name = COALESCE(target_name, ?),
                witnessed = MAX(witnessed, ?),
                deliberate = MIN(deliberate, ?),
                scale = MAX(scale, ?),
                quote = COALESCE(quote, ?)
             WHERE id = ? AND status = 'new'"
        )
        .bind(a.target_npc_id).bind(a.target_name).bind(a.witnessed).bind(a.deliberate)
        .bind(a.scale.clamp(0, 3)).bind(a.quote).bind(&id)
        .execute(pool).await?;
        return get(pool, &id).await?.ok_or_else(|| anyhow::anyhow!("Action not found"));
    }

    let here: Option<String> = sqlx::query_scalar("SELECT current_location_id FROM players WHERE campaign_id = ?")
        .bind(campaign_id).fetch_optional(pool).await?.flatten();
    let settlement = match &here {
        Some(id) => Some(world::settlement_of(pool, id).await?),
        None => None,
    };

    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO action_events
            (id, campaign_id, turn_id, event_type, target_npc_id, target_name, location_id,
             deliberate, succeeded, witnessed, provoked, was_hostile, scale, description, quote, source, game_step)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id).bind(campaign_id).bind(a.turn_id).bind(a.event_type)
    .bind(a.target_npc_id).bind(a.target_name).bind(&settlement)
    .bind(a.deliberate).bind(a.succeeded).bind(a.witnessed).bind(a.provoked).bind(a.was_hostile)
    .bind(a.scale.clamp(0, 3)).bind(a.description).bind(a.quote).bind(a.source).bind(step)
    .execute(pool).await?;
    get(pool, &id).await?.ok_or_else(|| anyhow::anyhow!("Action not found"))
}

/// A secret crime comes to light: mark it witnessed so it is scored again.
async fn expose_crime(
    pool: &SqlitePool, campaign_id: &str, victim: Option<&str>,
) -> Result<Option<ActionEvent>> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM action_events
         WHERE campaign_id = ?1 AND witnessed = 0
           AND event_type IN ('killing', 'assault', 'theft', 'destruction')
           AND (?2 IS NULL OR target_npc_id = ?2)
         ORDER BY rowid DESC LIMIT 1"
    )
    .bind(campaign_id).bind(victim).fetch_optional(pool).await?;
    let Some(id) = id else { return Ok(None) };

    sqlx::query(
        "UPDATE action_events SET witnessed = 1, status = 'new',
            description = description || ' It has now been discovered.' WHERE id = ?"
    )
    .bind(&id).execute(pool).await?;
    // The engine may have looked at this event while it was still secret.
    sqlx::query("DELETE FROM jobs WHERE kind = 'consequence' AND ref_id = ?")
        .bind(&id).execute(pool).await?;
    get(pool, &id).await
}

pub async fn get(pool: &SqlitePool, id: &str) -> Result<Option<ActionEvent>> {
    Ok(sqlx::query_as::<_, ActionEvent>("SELECT * FROM action_events WHERE id = ?")
        .bind(id).fetch_optional(pool).await?)
}

/// Actions recorded in the last two days, so the chronicler does not repeat them.
pub async fn recent(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<ActionEvent>> {
    let step = time::now_step(pool, campaign_id).await?;
    Ok(sqlx::query_as::<_, ActionEvent>(
        "SELECT * FROM action_events WHERE campaign_id = ? AND game_step >= ? ORDER BY rowid DESC LIMIT 15"
    )
    .bind(campaign_id).bind(step - 16).fetch_all(pool).await?)
}

/// Whether anyone other than the people named is at the player's location.
pub async fn anyone_watching(pool: &SqlitePool, campaign_id: &str, except: &[String]) -> Result<bool> {
    let present: Vec<String> = sqlx::query_scalar(
        "SELECT n.id FROM npcs n JOIN players p ON p.current_location_id = n.current_location_id
         WHERE p.campaign_id = ? AND n.is_alive = 1"
    )
    .bind(campaign_id).fetch_all(pool).await?;
    Ok(present.iter().any(|id| !except.contains(id)))
}

// ─── Scoring ──────────────────────────────────────────────────────────────────

/// The score and a readable breakdown of it.
fn score(e: &ActionEvent, target_role: Option<&str>) -> (i64, String) {
    let base = EVENT_TYPES.iter().find(|(t, ..)| *t == e.event_type).map_or(0, |(_, p, _)| *p);
    let crime = CRIMES.contains(&e.event_type.as_str());
    let has_target = e.target_npc_id.is_some() || e.target_name.is_some();
    let parts = [
        (e.event_type.as_str(), base),
        ("important target", if matches!(target_role, Some("merchant" | "official" | "guard" | "quest_giver")) { IMPORTANT_TARGET } else { 0 }),
        ("innocent target", if crime && has_target && !e.was_hostile && !e.provoked { INNOCENT_TARGET } else { 0 }),
        ("they attacked first", if e.provoked { PROVOKED } else { 0 }),
        ("witnessed", if e.witnessed { WITNESSED } else { 0 }),
        ("scale", e.scale),
        ("accident", if e.deliberate { 0 } else { ACCIDENT }),
        ("failed attempt", if e.succeeded { 0 } else { FAILED_ATTEMPT }),
    ];
    let detail = parts.iter().filter(|(_, p)| *p != 0)
        .map(|(name, p)| format!("{name} {p:+}")).collect::<Vec<_>>().join(", ");
    (parts.iter().map(|(_, p)| p).sum(), detail)
}

/// Scores every new action and queues the ones that matter.
pub async fn score_new(pool: &SqlitePool, campaign_id: &str) -> Result<()> {
    let events = sqlx::query_as::<_, ActionEvent>(
        "SELECT * FROM action_events WHERE campaign_id = ? AND status = 'new' ORDER BY rowid"
    )
    .bind(campaign_id).fetch_all(pool).await?;

    for e in events {
        let role: Option<String> = match &e.target_npc_id {
            Some(id) => sqlx::query_scalar("SELECT role FROM npcs WHERE id = ?")
                .bind(id).fetch_optional(pool).await?.flatten(),
            None => None,
        };
        let (points, mut detail) = score(&e, role.as_deref());

        // Some things always count. The engine can still decide nothing happens.
        let always = e.event_type == "quest_completed"
            || (e.event_type == "killing" && e.target_npc_id.is_some());
        let mut significant = always || points >= THRESHOLD;
        if !significant && points > 0 && CRIMES.contains(&e.event_type.as_str()) {
            let total = points as f64 + reputation(pool, &e).await?;
            if total >= REPUTATION_THRESHOLD {
                significant = true;
                detail = format!("{detail}; small acts here add up to {total:.1}");
            }
        }

        sqlx::query("UPDATE action_events SET score = ?, score_detail = ?, status = ? WHERE id = ?")
            .bind(points).bind(&detail)
            .bind(if significant { "queued" } else { "below_threshold" })
            .bind(&e.id)
            .execute(pool).await?;
        if significant {
            jobs::enqueue(pool, campaign_id, "consequence", &e.id).await?;
        }
        tracing::info!("Action {} scored {} ({}){}", e.event_type, points, detail,
            if significant { ", sent to the consequence engine" } else { "" });
    }
    Ok(())
}

/// Weight of the small crimes in the same place since the engine last reacted
/// there. Older ones count for less.
async fn reputation(pool: &SqlitePool, e: &ActionEvent) -> Result<f64> {
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT score, game_step FROM action_events
         WHERE campaign_id = ?1 AND location_id IS ?2 AND id != ?3
           AND status = 'below_threshold' AND score > 0
           AND event_type NOT IN ('heroic_deed', 'quest_completed')
           AND rowid > COALESCE((SELECT MAX(rowid) FROM action_events
                WHERE campaign_id = ?1 AND location_id IS ?2 AND status IN ('queued', 'processed')), 0)"
    )
    .bind(&e.campaign_id).bind(&e.location_id).bind(&e.id)
    .fetch_all(pool).await?;
    Ok(rows.iter().map(|(points, step)| {
        let days = (e.game_step - step).max(0) as f64 / 8.0;
        *points as f64 * 0.5f64.powf(days / REPUTATION_HALF_LIFE_DAYS)
    }).sum())
}

pub async fn set_status(pool: &SqlitePool, id: &str, status: &str) -> Result<()> {
    sqlx::query("UPDATE action_events SET status = ? WHERE id = ?")
        .bind(status).bind(id).execute(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event_type: &str) -> ActionEvent {
        ActionEvent {
            id: "e".into(), campaign_id: "c".into(), turn_id: None, event_type: event_type.into(),
            target_npc_id: Some("n".into()), target_name: Some("Mira".into()), location_id: None,
            deliberate: true, succeeded: true, witnessed: false, provoked: false, was_hostile: false,
            scale: 0, description: String::new(), quote: None, score: None, score_detail: None,
            status: "new".into(), game_step: 0,
        }
    }

    #[test]
    fn scores_match_the_review() {
        // Killing a friendly merchant in front of a witness.
        let e = ActionEvent { witnessed: true, ..event("killing") };
        assert_eq!(score(&e, Some("merchant")).0, 11);
        // Killing a bandit who attacked first.
        let e = ActionEvent { provoked: true, was_hostile: true, ..event("killing") };
        assert_eq!(score(&e, None).0, 1);
        // Slipping Mira's locket up a sleeve, unseen.
        let e = ActionEvent { scale: 1, ..event("theft") };
        assert_eq!(score(&e, Some("merchant")).0, 8);
    }
}
