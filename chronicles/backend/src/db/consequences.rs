//! What the world does in response to the player. The engine proposes entries;
//! this file checks them, decides when they are due, and applies them.

use anyhow::{bail, Result};
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{time, world};

pub const EFFECTS: [&str; 5] = ["story", "price_change", "shortage", "disposition_change", "investigation"];
pub const MAX_PER_EVENT: usize = 4;

const STEPS_PER_DAY: i64 = 8;
const MAX_DELAY_DAYS: i64 = 14;
const MAX_LENGTH_DAYS: i64 = 30;
const MAX_PRICE_CHANGE: i64 = 50;
const MAX_SHORTAGE: i64 = 75;
/// An investigation moves on one stage per day.
const STEPS_PER_STAGE: i64 = STEPS_PER_DAY;
pub const LAST_STAGE: i64 = 3;

const DISPOSITIONS: [&str; 5] = ["hostile", "unfriendly", "neutral", "friendly", "allied"];

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Consequence {
    pub id: String,
    pub effect_type: String,
    pub location_id: Option<String>,
    pub npc_id: Option<String>,
    pub amount: i64,
    pub disposition: Option<String>,
    pub description: String,
    pub due_step: i64,
    pub end_step: i64,
    pub status: String,
    pub stage: i64,
}

const COLUMNS: &str = "id, effect_type, location_id, npc_id, amount, disposition, description, \
                       due_step, end_step, status, stage";

#[derive(Debug, Default)]
pub struct Proposal<'a> {
    pub effect_type: &'a str,
    pub npc_id: Option<&'a str>,
    pub amount: i64,
    pub disposition: Option<&'a str>,
    pub description: &'a str,
    pub delay_days: i64,
    pub length_days: i64,
}

/// Checks a proposal and stores it. Limits its size, and merges it into the
/// same effect if one is already waiting or running in that place.
pub async fn add(
    pool: &SqlitePool, campaign_id: &str, event: &super::actions::ActionEvent, p: Proposal<'_>,
) -> Result<()> {
    if !EFFECTS.contains(&p.effect_type) {
        bail!("Unknown effect '{}'", p.effect_type);
    }
    if p.description.trim().is_empty() {
        bail!("A consequence needs a description");
    }
    let (mut amount, mut npc_id, mut disposition) = (0, None, None);
    match p.effect_type {
        "price_change" => {
            amount = p.amount.clamp(-MAX_PRICE_CHANGE, MAX_PRICE_CHANGE);
            if amount == 0 { bail!("A price change needs an amount in percent"); }
        }
        "shortage" => {
            amount = p.amount.abs().min(MAX_SHORTAGE);
            if amount == 0 { bail!("A shortage needs an amount in percent"); }
        }
        "disposition_change" => {
            let id = p.npc_id.unwrap_or("");
            let npc = world::get_npc(pool, id).await?.filter(|n| n.campaign_id == campaign_id)
                .ok_or_else(|| anyhow::anyhow!("No NPC has the id '{id}'"))?;
            if !npc.is_alive { bail!("{} is dead", npc.name); }
            let wanted = p.disposition.filter(|d| DISPOSITIONS.contains(d))
                .ok_or_else(|| anyhow::anyhow!("disposition must be one of {}", DISPOSITIONS.join(", ")))?;
            if wanted == npc.disposition { bail!("{} is already {wanted}", npc.name); }
            npc_id = Some(npc.id);
            disposition = Some(wanted);
        }
        "investigation" if !event.witnessed => {
            bail!("Nobody saw it, so there is nothing to investigate yet");
        }
        _ => {}
    }
    if matches!(p.effect_type, "price_change" | "shortage" | "investigation") && event.location_id.is_none() {
        bail!("This needs a place, and the event has none");
    }

    let due = event.game_step + p.delay_days.clamp(0, MAX_DELAY_DAYS) * STEPS_PER_DAY;
    let length = match p.effect_type {
        "disposition_change" => 0,
        // It must be able to reach its last stage.
        "investigation" => MAX_LENGTH_DAYS,
        _ => p.length_days.clamp(1, MAX_LENGTH_DAYS),
    };
    let end = due + length * STEPS_PER_DAY;

    if p.effect_type != "story" {
        let same: Option<Consequence> = sqlx::query_as::<_, Consequence>(&format!(
            "SELECT {COLUMNS} FROM consequences
             WHERE campaign_id = ? AND effect_type = ? AND location_id IS ? AND npc_id IS ?
               AND status != 'ended' LIMIT 1"
        ))
        .bind(campaign_id).bind(p.effect_type).bind(&event.location_id).bind(&npc_id)
        .fetch_optional(pool).await?;
        if let Some(same) = same {
            let stronger = if amount.abs() > same.amount.abs() { amount } else { same.amount };
            sqlx::query(
                "UPDATE consequences SET amount = ?, disposition = COALESCE(?, disposition),
                    due_step = MIN(due_step, ?), end_step = MAX(end_step, ?),
                    description = description || ' ' || ?, updated_at = datetime('now')
                 WHERE id = ?"
            )
            .bind(stronger).bind(disposition).bind(due).bind(end).bind(p.description.trim()).bind(&same.id)
            .execute(pool).await?;
            return Ok(());
        }
    }

    sqlx::query(
        "INSERT INTO consequences
            (id, campaign_id, event_id, effect_type, location_id, npc_id, amount, disposition,
             description, due_step, end_step)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(Uuid::new_v4().to_string()).bind(campaign_id).bind(&event.id).bind(p.effect_type)
    .bind(&event.location_id).bind(&npc_id).bind(amount).bind(disposition)
    .bind(p.description.trim()).bind(due).bind(end)
    .execute(pool).await?;
    Ok(())
}

pub async fn unfinished(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<Consequence>> {
    Ok(sqlx::query_as::<_, Consequence>(&format!(
        "SELECT {COLUMNS} FROM consequences WHERE campaign_id = ? AND status != 'ended' ORDER BY due_step, rowid"
    ))
    .bind(campaign_id).fetch_all(pool).await?)
}

/// Brings consequences up to date with the clock: starts the ones that are due,
/// moves investigations on, and ends the ones that are over.
pub async fn release_due(pool: &SqlitePool, campaign_id: &str) -> Result<()> {
    let now = time::now_step(pool, campaign_id).await?;
    for c in unfinished(pool, campaign_id).await? {
        if c.due_step > now {
            continue;
        }
        if c.effect_type == "disposition_change" {
            if let (Some(npc), Some(disposition)) = (&c.npc_id, &c.disposition) {
                world::update_npc(pool, campaign_id, npc, world::NpcChange {
                    disposition: Some(disposition),
                    note: Some(&c.description),
                    source: "code",
                    ..Default::default()
                }).await?;
            }
            end(pool, &c.id, "applied").await?;
            continue;
        }
        let stage = if c.effect_type == "investigation" {
            (1 + (now - c.due_step) / STEPS_PER_STAGE).min(LAST_STAGE)
        } else { 0 };
        // At its last stage an investigation waits for the player to come back.
        let waiting = stage == LAST_STAGE;
        // Every effect is live for at least one turn, even after a long journey.
        if c.end_step <= now && c.status == "active" && !waiting {
            end(pool, &c.id, "ran its course").await?;
        } else if c.status != "active" || stage != c.stage {
            sqlx::query(
                "UPDATE consequences SET status = 'active', stage = ?, updated_at = datetime('now') WHERE id = ?"
            )
            .bind(stage).bind(&c.id).execute(pool).await?;
        }
    }
    Ok(())
}

async fn end(pool: &SqlitePool, id: &str, outcome: &str) -> Result<()> {
    sqlx::query(
        "UPDATE consequences SET status = 'ended', outcome = ?, updated_at = datetime('now') WHERE id = ?"
    )
    .bind(outcome).bind(id).execute(pool).await?;
    Ok(())
}

/// Ends a consequence because the story settled it, such as an arrest.
pub async fn resolve(pool: &SqlitePool, campaign_id: &str, id: &str, outcome: &str) -> Result<()> {
    let found = sqlx::query(
        "UPDATE consequences SET status = 'ended', outcome = ?, updated_at = datetime('now')
         WHERE id = ? AND campaign_id = ? AND status = 'active'"
    )
    .bind(outcome).bind(id).bind(campaign_id).execute(pool).await?.rows_affected();
    if found == 0 {
        bail!("No active consequence has the id '{id}'");
    }
    Ok(())
}

/// Active effects the player would notice where they are.
pub async fn active_at(pool: &SqlitePool, campaign_id: &str, location_id: Option<&str>) -> Result<Vec<Consequence>> {
    let here = match location_id {
        Some(id) => Some(world::settlement_of(pool, id).await?),
        None => None,
    };
    Ok(unfinished(pool, campaign_id).await?.into_iter()
        .filter(|c| c.status == "active" && (c.location_id.is_none() || c.location_id == here))
        .collect())
}

/// Percent change in price and percent of stock missing where the player is.
pub async fn shop_effects(pool: &SqlitePool, campaign_id: &str, location_id: Option<&str>) -> Result<(i64, i64)> {
    let (mut price, mut shortage) = (0, 0);
    for c in active_at(pool, campaign_id, location_id).await? {
        match c.effect_type.as_str() {
            "price_change" => price += c.amount,
            "shortage" => shortage += c.amount,
            _ => {}
        }
    }
    Ok((price.clamp(-MAX_PRICE_CHANGE, MAX_PRICE_CHANGE), shortage.min(MAX_SHORTAGE)))
}
