//! One turn, from the player's message to the reply. Code owns the order of
//! events: open the turn, build the scene, let the storyteller act, then save
//! everything together or nothing at all.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{assistant, executor, packet, prompt, user, LlmClient, Request, ToolUse};
use crate::db::{campaign, combat, consequences, jobs, memory, player, shop, turns::{self, Turn}, Tx};
use crate::models::SendMessageRequest;
use crate::rules::{self, RollRequest, Verdict};
use crate::tools;

/// Model calls allowed in one turn. The last one may only write prose.
const MAX_STEPS: usize = 14;

/// How much history to send. The start moves in jumps so the cached part of the
/// prompt stays the same for several turns.
const HISTORY_MIN: i64 = 30;
const HISTORY_JUMP: i64 = 20;

/// Summarize when this many messages are waiting, and leave the latest ones.
const ARCHIVE_AT: usize = 30;
const ARCHIVE_KEEP: usize = 10;

const STATES: [&str; 5] = ["exploration", "combat", "dialogue", "rest", "shopping"];

/// What the frontend has to do after the turn.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Effects {
    tools_used: Vec<String>,
    needs_initiative: bool,
    needs_shop: bool,
}

/// The conversation of the turn in progress. Only ever added to: the API
/// rejects thinking blocks if anything before them has changed.
#[derive(Debug, Serialize, Deserialize)]
struct Conversation {
    messages: Vec<Value>,
    /// How many of them are earlier turns.
    history: usize,
    effects: Effects,
    /// Results that go back together with the roll the player owes.
    waiting_results: Vec<Value>,
}

enum Outcome {
    Done { prose: String, state: Option<String> },
    Roll { prose: String, request: RollRequest },
}

/// Plays a turn, or picks up one that was already started. The caller must hold
/// the campaign's lock.
pub async fn play(pool: &SqlitePool, llm: &LlmClient, req: &SendMessageRequest) -> Result<Value> {
    let id = req.turn_id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut existing = turns::get(pool, &id).await?;
    if existing.is_none() && req.roll_result.is_some() {
        existing = turns::awaiting_roll(pool, &req.campaign_id).await?;
    }

    if let Some(turn) = existing {
        if turn.campaign_id != req.campaign_id {
            bail!("That turn belongs to another campaign");
        }
        match (turn.status.as_str(), &req.roll_result) {
            ("completed", _) | ("awaiting_roll", None) => {
                return Ok(serde_json::from_str(turn.response_json.as_deref().unwrap_or("null"))?);
            }
            ("awaiting_roll", Some(roll)) => {
                let result = resume(pool, llm, &turn, roll.result).await;
                return failed_if_error(pool, &turn.id, result).await;
            }
            ("abandoned", _) => bail!("The story has moved on from that roll"),
            _ => {}   // failed or cut off: nothing was saved, so start it again
        }
    }

    turns::abandon_waiting(pool, &req.campaign_id).await?;
    turns::open(pool, &id, &req.campaign_id, &req.session_id, &req.content).await?;
    let turn = turns::get(pool, &id).await?.ok_or_else(|| anyhow!("The turn could not be opened"))?;
    let result = start(pool, llm, &turn).await;
    failed_if_error(pool, &id, result).await
}

async fn failed_if_error(pool: &SqlitePool, id: &str, result: Result<Value>) -> Result<Value> {
    if let Err(e) = &result {
        tracing::error!("Turn {id} failed and nothing was saved: {e:#}");
        turns::fail(pool, id, &format!("{e:#}")).await?;
    }
    result
}

async fn start(pool: &SqlitePool, llm: &LlmClient, turn: &Turn) -> Result<Value> {
    let p = player::get_player_by_campaign(pool, &turn.campaign_id).await?
        .ok_or_else(|| anyhow!("Player not found"))?;
    consequences::release_due(pool, &turn.campaign_id).await?;
    let scene = packet::build(pool, &p, &turn.player_input).await?;
    let mut messages = history(pool, &turn.campaign_id).await?;
    let history = messages.len();
    messages.push(json!({"role": "user", "content": [
        {"type": "text", "text": scene},
        {"type": "text", "text": format!("THE PLAYER\n{}", turn.player_input)},
    ]}));

    let talk = Conversation { messages, history, effects: Effects::default(), waiting_results: vec![] };
    let said = (!turn.player_input.starts_with("[COMBAT RESOLVED")).then(|| turn.player_input.clone());
    advance(pool, llm, turn, talk, said, vec![]).await
}

async fn resume(pool: &SqlitePool, llm: &LlmClient, turn: &Turn, rolled: i64) -> Result<Value> {
    let missing = || anyhow!("The paused turn is incomplete");
    let mut talk: Conversation = serde_json::from_str(turn.paused_json.as_deref().ok_or_else(missing)?)?;
    let request: RollRequest = serde_json::from_str(turn.roll_json.as_deref().ok_or_else(missing)?)?;
    let mut rolls: Vec<Verdict> = serde_json::from_str(&turn.rolls_json)?;

    let verdict = request.judge(rolled);
    let mut results = std::mem::take(&mut talk.waiting_results);
    results.push(json!({
        "type": "tool_result",
        "tool_use_id": request.tool_call_id,
        "content": json!({
            "verdict": if verdict.success { "SUCCESS" } else { "FAILURE" },
            "margin": verdict.margin, "skill": verdict.skill,
            "roll": verdict.roll, "modifier": verdict.modifier, "total": verdict.total, "dc": verdict.dc,
        }).to_string(),
    }));
    talk.messages.push(json!({"role": "user", "content": results}));

    let line = verdict.line();
    rolls.push(verdict);
    advance(pool, llm, turn, talk, Some(line), rolls).await
}

/// Runs the storyteller until it finishes or needs a roll, then saves. `said`
/// is the player's side of the story for the message history.
async fn advance(
    pool: &SqlitePool, llm: &LlmClient, turn: &Turn,
    mut talk: Conversation, said: Option<String>, rolls: Vec<Verdict>,
) -> Result<Value> {
    // Dropping this on any error below undoes everything the tools did.
    let mut tx = Tx::idle(pool).await?;
    let outcome = tell(&mut tx, llm, turn, &mut talk).await?;

    tx.begin().await?;
    let db = tx.pool();
    let save = |role: &'static str, text: String| async move {
        campaign::save_message(db, &turn.session_id, &turn.campaign_id, role, &text, None).await
    };
    if let Some(said) = said {
        save("user", said).await?;
    }
    let narrative = |new: &str| [turn.narrative.trim(), new].iter()
        .filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n\n");
    let rolls = json!(rolls);

    let response = match outcome {
        Outcome::Roll { prose, request } => {
            if !prose.is_empty() {
                save("assistant", prose.clone()).await?;
            }
            let response = json!({
                "type": "roll_request",
                "turn_id": turn.id,
                "roll": request,
                "opening_narrative": prose,
            });
            turns::pause(db, &turn.id, &narrative(&prose), &rolls, &json!(request),
                &serde_json::to_string(&talk)?, &response).await?;
            response
        }
        Outcome::Done { prose, state } => {
            save("assistant", prose.clone()).await?;
            let state = if talk.effects.needs_initiative { Some("combat".into()) }
                else if talk.effects.needs_shop { Some("shopping".into()) }
                else { state };
            let response = json!({
                "type": "narrative",
                "turn_id": turn.id,
                "content": prose,
                "new_state": state,
                "needs_initiative": talk.effects.needs_initiative,
                "needs_shop": talk.effects.needs_shop,
                "tools_used": talk.effects.tools_used,
            });
            turns::complete(db, &turn.id, &narrative(&prose), &rolls, &response).await?;
            jobs::enqueue(db, &turn.campaign_id, "chronicle", &turn.id).await?;
            queue_archive(db, &turn.campaign_id, ARCHIVE_AT, ARCHIVE_KEEP).await?;
            response
        }
    };
    tx.commit().await?;
    Ok(response)
}

/// Queues a chapter summary once enough messages are waiting for one.
pub async fn queue_archive(pool: &SqlitePool, campaign_id: &str, at_least: usize, keep: usize) -> Result<()> {
    let done = memory::chapters(pool, campaign_id).await?.last().map_or(0, |c| c.last_message);
    let waiting = campaign::story_after(pool, campaign_id, done).await?;
    if waiting.len() >= at_least.max(keep + 1) {
        let upto = waiting[waiting.len() - keep - 1].position;
        jobs::enqueue(pool, campaign_id, "archive", &format!("{campaign_id}:{upto}")).await?;
    }
    Ok(())
}

/// Recent messages, across sessions, starting with one from the player.
async fn history(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<Value>> {
    let total = campaign::count_story(pool, campaign_id).await?;
    let skip = if total <= HISTORY_MIN + HISTORY_JUMP { 0 }
        else { (total - HISTORY_MIN) / HISTORY_JUMP * HISTORY_JUMP };
    Ok(campaign::story_from(pool, campaign_id, skip).await?.into_iter()
        .filter(|l| !l.content.trim().is_empty())
        .skip_while(|l| l.role != "user")
        .map(|l| if l.role == "user" { user(&l.content) } else { assistant(&l.content) })
        .collect())
}

async fn tell(tx: &mut Tx, llm: &LlmClient, turn: &Turn, talk: &mut Conversation) -> Result<Outcome> {
    let tools = anthropic_tools();
    let system = json!([{
        "type": "text", "text": prompt::STORYTELLER, "cache_control": {"type": "ephemeral"},
    }]);
    let mut prose: Vec<String> = vec![];
    let mut state: Option<String> = None;
    let mut reminded = false;

    for step in 1..=MAX_STEPS {
        let reply = llm.storyteller(Request {
            system: system.clone(),
            messages: &with_cache_marks(talk),
            tools: &tools,
            forbid_tools: step == MAX_STEPS,
            schema: None,
        }).await?;

        let (text, tag) = split_state(&reply.text());
        if !text.is_empty() { prose.push(text); }
        if tag.is_some() { state = tag; }
        let calls = reply.tool_uses();
        if !reply.content.is_empty() {
            talk.messages.push(json!({"role": "assistant", "content": reply.content}));
        }

        if calls.is_empty() {
            // Rules that code can check are checked here, once.
            let reminder = if reminded || step >= MAX_STEPS - 1 { None }
                else { broken_rule(tx.pool(), turn, talk, &prose, state.as_deref()).await? };
            if let Some(reminder) = reminder {
                tracing::warn!("Reminding the storyteller: {reminder}");
                talk.messages.push(user(reminder));
                reminded = true;
                continue;
            }
            if prose.is_empty() {
                bail!("The storyteller returned an empty reply");
            }
            return Ok(Outcome::Done { prose: prose.join("\n\n"), state });
        }

        let (results, roll) = run_tools(tx, turn, talk, &calls).await?;
        match roll {
            Some(request) => {
                talk.waiting_results = results;
                // Some models only return prose at the end of a turn, so the
                // lead-up to a roll also has a place in the tool call.
                let lead_in = calls.iter().find(|c| c.id == request.tool_call_id)
                    .and_then(|c| c.input["lead_in"].as_str()).map(str::trim).unwrap_or("");
                if prose.is_empty() && !lead_in.is_empty() {
                    prose.push(split_state(lead_in).0);
                }
                return Ok(Outcome::Roll { prose: prose.join("\n\n"), request });
            }
            None => talk.messages.push(json!({"role": "user", "content": results})),
        }
    }
    bail!("The storyteller did not finish the turn")
}

async fn broken_rule(
    pool: &SqlitePool, turn: &Turn, talk: &Conversation, prose: &[String], state: Option<&str>,
) -> Result<Option<&'static str>> {
    if prose.is_empty() {
        return Ok(Some("(From the game, not the player.) You have not written anything yet. Write the narration for this turn now, and end with the state tag."));
    }
    if state == Some("combat") && !talk.effects.needs_initiative
        && combat::get_active_encounter(pool, &turn.campaign_id).await?.is_none()
    {
        return Ok(Some("(From the game, not the player.) You ended with [STATE:combat], but no combat was started, so the combat screen cannot open. If a fight has broken out, call start_combat now. If not, reply with only the right state tag. Your prose is already shown, so do not write more."));
    }
    if state == Some("shopping") && !talk.effects.needs_shop
        && shop::get_active_shop(pool, &turn.campaign_id).await?.is_none()
    {
        return Ok(Some("(From the game, not the player.) You ended with [STATE:shopping], but no shop is open, so the shop screen cannot open. If the player is shopping, call open_shop now with its items. If not, reply with only the right state tag. Your prose is already shown, so do not write more."));
    }
    Ok(None)
}

/// Runs every tool in a reply and returns a result for each. A roll is not run:
/// it pauses the turn, and its result is added when the player has rolled.
async fn run_tools(
    tx: &mut Tx, turn: &Turn, talk: &mut Conversation, calls: &[ToolUse],
) -> Result<(Vec<Value>, Option<RollRequest>)> {
    let mut results = vec![];
    let mut roll: Option<RollRequest> = None;
    for call in calls {
        if call.name == "request_roll" && roll.is_none() {
            match roll_request(tx.pool(), turn, call).await {
                Ok(request) => roll = Some(request),
                Err(e) => results.push(tool_result(call, Err(e))),
            }
            continue;
        }
        let result = if call.name == "request_roll" {
            Err(anyhow!("Only one roll at a time. Ask for this one again after the first result."))
        } else {
            run_tool(tx, turn, call).await?
        };
        if result.is_ok() {
            match call.name.as_str() {
                "start_combat" => talk.effects.needs_initiative = true,
                "open_shop" => talk.effects.needs_shop = true,
                _ => {}
            }
            talk.effects.tools_used.push(call.name.clone());
        }
        results.push(tool_result(call, result));
    }
    Ok((results, roll))
}

/// The outer error means the save itself failed and the turn must stop. The
/// inner one goes back to the storyteller, with the tool's changes undone.
async fn run_tool(tx: &mut Tx, turn: &Turn, call: &ToolUse) -> Result<Result<Value>> {
    tracing::info!("Tool {} {}", call.name, call.input);
    if tools::is_read_only(&call.name) {
        return Ok(executor::execute_tool(tx.pool(), &turn.campaign_id, &turn.id, &call.name, &call.input).await);
    }
    tx.begin().await?;
    let db = tx.pool();
    sqlx::query("SAVEPOINT tool").execute(db).await?;
    let result = executor::execute_tool(db, &turn.campaign_id, &turn.id, &call.name, &call.input).await;
    if result.is_err() {
        sqlx::query("ROLLBACK TO tool").execute(db).await?;
    }
    sqlx::query("RELEASE tool").execute(db).await?;
    Ok(result)
}

async fn roll_request(pool: &SqlitePool, turn: &Turn, call: &ToolUse) -> Result<RollRequest> {
    let p = player::get_player_by_campaign(pool, &turn.campaign_id).await?
        .ok_or_else(|| anyhow!("Player not found"))?;
    let skill = call.input["skill"].as_str().filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("'skill' is required"))?;
    let dc = call.input["dc"].as_i64().ok_or_else(|| anyhow!("'dc' must be a whole number"))?;
    let die = call.input["die"].as_str().unwrap_or("d20");
    let (modifier, modifier_detail) = rules::modifier_for(pool, &p, skill, die).await?;
    Ok(RollRequest {
        tool_call_id: call.id.clone(),
        die: die.to_string(),
        skill: skill.to_string(),
        dc: dc.clamp(1, 100),
        reason: call.input["reason"].as_str().unwrap_or("").to_string(),
        modifier,
        modifier_detail,
    })
}

fn tool_result(call: &ToolUse, result: Result<Value>) -> Value {
    match result {
        Ok(value) => json!({"type": "tool_result", "tool_use_id": call.id, "content": value.to_string()}),
        Err(e) => {
            tracing::warn!("Tool {} failed: {e:#}", call.name);
            json!({"type": "tool_result", "tool_use_id": call.id, "is_error": true, "content": format!("{e:#}")})
        }
    }
}

/// Marks the end of the earlier turns and the end of this one for caching.
fn with_cache_marks(talk: &Conversation) -> Vec<Value> {
    let mut messages = talk.messages.clone();
    let last = messages.len() - 1;
    for index in [talk.history.checked_sub(1), Some(last)].into_iter().flatten() {
        if let Some(block) = messages[index]["content"].as_array_mut().and_then(|c| c.last_mut()) {
            block["cache_control"] = json!({"type": "ephemeral"});
        }
    }
    messages
}

fn anthropic_tools() -> Vec<Value> {
    tools::storyteller_tools().iter().map(|t| {
        let f = &t["function"];
        json!({"name": f["name"], "description": f["description"], "input_schema": f["parameters"]})
    }).collect()
}

/// Removes state tags from prose and returns the last valid one.
fn split_state(text: &str) -> (String, Option<String>) {
    let tag = regex::Regex::new(r"\[STATE:\s*(\w+)\s*\]").expect("valid pattern");
    let state = tag.captures_iter(text).last()
        .map(|c| c[1].to_lowercase()).filter(|s| STATES.contains(&s.as_str()));
    (tag.replace_all(text, "").trim().to_string(), state)
}

#[cfg(test)]
mod tests {
    use super::split_state;

    #[test]
    fn state_tags_never_reach_the_player() {
        assert_eq!(split_state("Steel rings.\n\n[STATE:combat]"), ("Steel rings.".into(), Some("combat".into())));
        assert_eq!(split_state("[STATE:banana] Hi"), ("Hi".into(), None));
    }
}
