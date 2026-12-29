//! Background agents. Each one reads a finished part of the story and returns
//! JSON. None of them have tools: code checks what they propose, and only then
//! saves it.
//!
//! - The chronicler records what changed in a turn.
//! - The consequence engine decides how the world reacts to what the player did.
//! - The archivist turns older messages into chapter summaries.

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

use super::{packet, user, LlmClient};
use crate::db::{
    actions::{self, NewAction, EVENT_TYPES},
    campaign, consequences::{self, Proposal},
    jobs::{self, Job},
    memory::{self, Fact, NewFact, SUBJECT_TYPES}, player, quests, turns,
    world::{self, NpcChange, NPC_ROLES}, Tx,
};
use crate::rules::Verdict;

const DISPOSITIONS: [&str; 5] = ["hostile", "unfriendly", "neutral", "friendly", "allied"];

// ─── Worker ───────────────────────────────────────────────────────────────────

/// Runs background jobs one at a time, in order, so that each turn is recorded
/// before the next one.
pub async fn work(pool: SqlitePool, llm: LlmClient, wake: Arc<Notify>) {
    if let Err(e) = jobs::requeue_interrupted(&pool).await {
        tracing::error!("Could not requeue background jobs: {e:#}");
    }
    loop {
        match jobs::next(&pool).await {
            Ok(Some(job)) => run(&pool, &llm, &job).await,
            Ok(None) => {
                // The timeout picks up jobs that are waiting to be tried again.
                let _ = tokio::time::timeout(Duration::from_secs(5), wake.notified()).await;
            }
            Err(e) => {
                tracing::error!("Could not read background jobs: {e:#}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

pub async fn run(pool: &SqlitePool, llm: &LlmClient, job: &Job) {
    let result = match job.kind.as_str() {
        "chronicle" => chronicle(pool, llm, job).await,
        "consequence" => consequence(pool, llm, job).await,
        "archive" => archive(pool, llm, job).await,
        other => Err(anyhow!("Unknown job '{other}'")),
    };
    let Err(e) = result else { return };
    tracing::warn!("Background job {} ({}) failed: {e:#}", job.id, job.kind);
    let after = async {
        if jobs::fail(pool, job, &format!("{e:#}")).await? {
            match job.kind.as_str() {
                // Anything code recorded itself still has to be scored.
                "chronicle" => actions::score_new(pool, &job.campaign_id).await?,
                "consequence" => actions::set_status(pool, &job.ref_id, "failed").await?,
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    if let Err(e) = after.await {
        tracing::error!("Could not record the failed job: {e:#}");
    }
}

// ─── Chronicler ───────────────────────────────────────────────────────────────

const CHRONICLER: &str = "You keep the records for a fantasy roleplaying game. You are given one turn of the story and what the \
records already say. Return what the turn changed, and nothing else.

- Record only what the text states. Never guess, and never record plans, possibilities or mood.
- Every entry needs a quote: a short passage copied exactly, character for character, from THE TURN.
- Use the ids you are given. Leave an id empty if there is none. Never make one up.
- facts: lasting things worth remembering in 50 turns, such as secrets, relationships, promises kept, injuries, names, \
history and changes to places. Write each as one full sentence that makes sense alone and uses names, not pronouns. Skip \
anything already recorded, and skip scenery, small talk, money and item counts.
- If a new fact replaces a recorded one, put the old fact's id in supersedes. Otherwise use 0.
- known_to_player is false only for things the player's character has not learned.
- importance: 1 is a detail, 2 matters to this part of the story, 3 matters to the whole campaign.
- new_npcs: named people who are not in the records yet.
- npc_changes: a recorded person's attitude to the player clearly changed, or they died in this turn.
- quest_updates: a listed quest, promise or debt was settled in this turn. new_quests: the player agreed to something new \
that is not listed.
- actions: significant things the player did, from the list of types. Do not repeat one that is already recorded. Most \
turns have none. Something the player only tried, said or planned is not a success. Use \"unclear\" if you cannot tell. \
witnessed is true if someone other than the target saw it or found out. provoked is true if the target attacked first. \
scale is 0 for ordinary, 1 for valuable or serious, 2 for grave, 3 for a disaster affecting many people.
- Empty lists are fine and common.";

#[derive(Debug, Default, Deserialize)]
struct Chronicle {
    facts: Vec<FactEntry>,
    new_npcs: Vec<NpcEntry>,
    npc_changes: Vec<NpcChangeEntry>,
    quest_updates: Vec<QuestUpdateEntry>,
    new_quests: Vec<QuestEntry>,
    actions: Vec<ActionEntry>,
}

#[derive(Debug, Deserialize)]
struct FactEntry {
    subject_type: String, subject_id: String, subject_name: String, content: String,
    importance: i64, known_to_player: bool, supersedes: i64, quote: String,
}
#[derive(Debug, Deserialize)]
struct NpcEntry {
    name: String, description: String, occupation: String, role: String, disposition: String,
    is_with_player: bool, quote: String,
}
#[derive(Debug, Deserialize)]
struct NpcChangeEntry { npc_id: String, disposition: String, died: bool, quote: String }
#[derive(Debug, Deserialize)]
struct QuestUpdateEntry { quest_id: String, status: String, note: String, quote: String }
#[derive(Debug, Deserialize)]
struct QuestEntry { kind: String, title: String, description: String, giver_npc_id: String, quote: String }
#[derive(Debug, Deserialize)]
struct ActionEntry {
    r#type: String, target_npc_id: String, target_name: String, description: String,
    deliberate: bool, succeeded: bool, witnessed: bool, provoked: bool, target_was_hostile: bool,
    scale: i64, quote: String,
}

/// An object schema with every property required, as structured outputs need.
fn object(properties: Value) -> Value {
    let required: Vec<_> = properties.as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn list(properties: Value) -> Value {
    json!({"type": "array", "items": object(properties)})
}

fn chronicle_schema() -> Value {
    let (text, yes_no, number) = (json!({"type": "string"}), json!({"type": "boolean"}), json!({"type": "integer"}));
    let one_of = |values: &[&str], extra: &str| {
        let mut all = values.to_vec();
        if !extra.is_empty() { all.push(extra); }
        json!({"type": "string", "enum": all})
    };
    let types: Vec<&str> = EVENT_TYPES.iter().map(|(t, ..)| *t).collect();
    object(json!({
        "facts": list(json!({
            "subject_type": one_of(&SUBJECT_TYPES, ""), "subject_id": text, "subject_name": text, "content": text,
            "importance": number, "known_to_player": yes_no, "supersedes": number, "quote": text,
        })),
        "new_npcs": list(json!({
            "name": text, "description": text, "occupation": text, "role": one_of(&NPC_ROLES, ""),
            "disposition": one_of(&DISPOSITIONS, ""), "is_with_player": yes_no, "quote": text,
        })),
        "npc_changes": list(json!({
            "npc_id": text, "disposition": one_of(&DISPOSITIONS, "unchanged"), "died": yes_no, "quote": text,
        })),
        "quest_updates": list(json!({
            "quest_id": text, "status": one_of(&quests::STATUSES, ""), "note": text, "quote": text,
        })),
        "new_quests": list(json!({
            "kind": one_of(&quests::KINDS, ""), "title": text, "description": text, "giver_npc_id": text, "quote": text,
        })),
        "actions": list(json!({
            "type": one_of(&types, "unclear"), "target_npc_id": text, "target_name": text, "description": text,
            "deliberate": yes_no, "succeeded": yes_no, "witnessed": yes_no, "provoked": yes_no,
            "target_was_hostile": yes_no, "scale": number, "quote": text,
        })),
    }))
}

async fn chronicle(pool: &SqlitePool, llm: &LlmClient, job: &Job) -> Result<()> {
    let campaign_id = job.campaign_id.as_str();
    let turn = turns::get(pool, &job.ref_id).await?.ok_or_else(|| anyhow!("The turn no longer exists"))?;
    let rolls: Vec<Verdict> = serde_json::from_str(&turn.rolls_json).unwrap_or_default();
    let mut story = format!("Player: {}\n", turn.player_input);
    for roll in &rolls { let _ = writeln!(story, "{}", roll.line()); }
    let _ = writeln!(story, "\nStoryteller: {}", turn.narrative);

    let mut messages = vec![user(&format!("{}\nTHE TURN\n{story}", records(pool, campaign_id, &story).await?))];
    let (value, reply) = llm.background_json(CHRONICLER, &messages, chronicle_schema()).await?;
    let (mut accepted, mut problems) = check(pool, campaign_id, &story, serde_json::from_value(value)?).await?;

    if !problems.is_empty() {
        messages.push(json!({"role": "assistant", "content": reply.content}));
        messages.push(user(&format!(
            "Some entries were rejected:\n{}\n\nReturn the whole record again with those entries fixed. \
             Leave an entry out if the text does not support it.", bullets(&problems))));
        // If the correction itself fails, the entries that passed are still good.
        match llm.background_json(CHRONICLER, &messages, chronicle_schema()).await {
            Ok((value, _)) => {
                (accepted, problems) = check(pool, campaign_id, &story, serde_json::from_value(value)?).await?;
            }
            Err(e) => problems.push(format!("The correction failed: {e:#}")),
        }
    }

    let tx = Tx::start(pool).await?;
    let db = tx.pool();
    save_chronicle(db, campaign_id, &turn.id, &accepted).await?;
    actions::score_new(db, campaign_id).await?;
    jobs::finish(db, job.id, (!problems.is_empty()).then(|| format!("Rejected: {}", problems.join("; "))).as_deref()).await?;
    tx.commit().await
}

/// What the records already say about the people, places and quests involved.
async fn records(pool: &SqlitePool, campaign_id: &str, story: &str) -> Result<String> {
    let mut out = String::from("THE RECORDS\n");
    let mut facts: Vec<Fact> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    let here = player::get_player_by_campaign(pool, campaign_id).await?;
    if let Some(p) = &here {
        let _ = writeln!(out, "The player's character is {} [{}].", p.name, p.id);
        facts.extend(memory::about(pool, campaign_id, &p.id, 10).await?);
    }

    let mut ids: Vec<(String, String)> = vec![];
    if let Some(place) = here.and_then(|p| p.current_location_id) {
        ids.push(("location".into(), place.clone()));
        ids.extend(world::get_npcs_at_location(pool, &place).await?.into_iter().map(|n| ("npc".into(), n.id)));
    }
    let aliases = world::aliases(pool, campaign_id).await?;
    ids.extend(packet::mentions(&aliases, story, 30).into_iter().map(|a| (a.entity_type.clone(), a.entity_id.clone())));
    out.push_str("People and places:\n");
    for (kind, id) in ids {
        if !seen.insert(id.clone()) { continue; }
        if kind == "npc" {
            let Some(n) = world::get_npc(pool, &id).await? else { continue };
            let _ = writeln!(out, "- {} [{}], person, {}, {}", n.name, n.id, n.disposition,
                if n.is_alive { "alive" } else { "dead" });
        } else {
            let Some(l) = world::get_location(pool, &id).await? else { continue };
            let _ = writeln!(out, "- {} [{}], place", l.name, l.id);
        }
        facts.extend(memory::about(pool, campaign_id, &id, 10).await?);
    }

    out.push_str("Open quests, promises and debts:\n");
    for q in quests::open(pool, campaign_id).await? {
        let _ = writeln!(out, "- {} [{}], {}. {}", q.title, q.id, q.kind, q.description);
        facts.extend(memory::about(pool, campaign_id, &q.id, 3).await?);
    }
    facts.extend(memory::search(pool, campaign_id, story, 15, false).await?);
    out.push_str("Facts already recorded, with their ids:\n");
    let mut shown = HashSet::new();
    for f in facts {
        if shown.insert(f.id) { let _ = writeln!(out, "- {}: {}: {}", f.id, f.subject_name, f.content); }
    }
    out.push_str("Actions already recorded:\n");
    for a in actions::recent(pool, campaign_id).await? {
        let _ = writeln!(out, "- {}: {}", a.event_type, a.description);
    }
    out.push_str("Action types:\n");
    for (name, _, meaning) in EVENT_TYPES { let _ = writeln!(out, "- {name}: {meaning}"); }
    Ok(out)
}

/// Splits the entries into those that hold up and the problems with the rest.
async fn check(pool: &SqlitePool, campaign_id: &str, story: &str, c: Chronicle) -> Result<(Chronicle, Vec<String>)> {
    let story = plain(story);
    let quoted = |quote: &str| {
        let q = plain(quote);
        let q = q.trim_matches(|c: char| c == '"' || c == '.' || c.is_whitespace());
        q.chars().count() >= 6 && story.contains(q)
    };
    let mut ok = Chronicle::default();
    let mut bad: Vec<String> = vec![];
    let unquoted = |what: &str, quote: &str| format!("{what}: the quote \"{quote}\" is not in the turn word for word");

    for f in c.facts {
        let problem = if !quoted(&f.quote) { Some(unquoted(&format!("Fact \"{}\"", f.content), &f.quote)) }
            else if f.content.trim().is_empty() || f.subject_name.trim().is_empty() { Some("A fact has no content or subject".into()) }
            else if !f.subject_id.is_empty() && !subject_exists(pool, campaign_id, &f.subject_type, &f.subject_id).await? {
                Some(format!("Fact \"{}\": no {} has the id '{}'", f.content, f.subject_type, f.subject_id))
            }
            else if f.supersedes != 0 {
                match memory::get_current(pool, campaign_id, f.supersedes).await? {
                    None => Some(format!("Fact \"{}\": there is no current fact {}", f.content, f.supersedes)),
                    Some(old) if !f.subject_id.is_empty() && old.subject_id.as_deref().is_some_and(|id| id != f.subject_id) =>
                        Some(format!("Fact \"{}\": fact {} is about {}, not {}", f.content, old.id, old.subject_name, f.subject_name)),
                    Some(_) => None,
                }
            }
            else { None };
        match problem { Some(p) => bad.push(p), None => ok.facts.push(f) }
    }
    for n in c.new_npcs {
        let known = world::find_npc_exact(pool, campaign_id, &n.name).await?;
        let problem = if !quoted(&n.quote) { Some(unquoted(&format!("New person {}", n.name), &n.quote)) }
            else if n.name.trim().is_empty() || !story.contains(&plain(&n.name)) { Some(format!("The name '{}' is not in the turn", n.name)) }
            else { known.map(|k| format!("{} is already recorded with the id {}", n.name, k.id)) };
        match problem { Some(p) => bad.push(p), None => ok.new_npcs.push(n) }
    }
    for n in c.npc_changes {
        let npc = world::get_npc(pool, &n.npc_id).await?.filter(|x| x.campaign_id == campaign_id);
        let problem = match &npc {
            None => Some(format!("No person has the id '{}'", n.npc_id)),
            Some(x) if !quoted(&n.quote) => Some(unquoted(&format!("Change to {}", x.name), &n.quote)),
            // Death cannot be undone by a later correction, so it needs the name.
            Some(x) if n.died && !names(&x.name, &n.quote) =>
                Some(format!("Death of {}: the quote must name them", x.name)),
            _ => None,
        };
        match problem { Some(p) => bad.push(p), None => ok.npc_changes.push(n) }
    }
    for q in c.quest_updates {
        let problem = if quests::get(pool, campaign_id, &q.quest_id).await?.is_none() { Some(format!("No quest has the id '{}'", q.quest_id)) }
            else if !quoted(&q.quote) { Some(unquoted("Quest update", &q.quote)) }
            else { None };
        match problem { Some(p) => bad.push(p), None => ok.quest_updates.push(q) }
    }
    for q in c.new_quests {
        let problem = if !quoted(&q.quote) { Some(unquoted(&format!("Quest \"{}\"", q.title), &q.quote)) }
            else if q.title.trim().is_empty() { Some("A quest has no title".into()) }
            else if !q.giver_npc_id.is_empty() && !subject_exists(pool, campaign_id, "npc", &q.giver_npc_id).await? {
                Some(format!("Quest \"{}\": no person has the id '{}'", q.title, q.giver_npc_id))
            }
            else { None };
        match problem { Some(p) => bad.push(p), None => ok.new_quests.push(q) }
    }
    for a in c.actions {
        let target = if a.target_npc_id.is_empty() { None } else { world::get_npc(pool, &a.target_npc_id).await?.filter(|x| x.campaign_id == campaign_id) };
        let dies_now = ok.npc_changes.iter().any(|n| n.died && n.npc_id == a.target_npc_id);
        let problem = if !quoted(&a.quote) { Some(unquoted(&format!("Action {}", a.r#type), &a.quote)) }
            else if !a.target_npc_id.is_empty() && target.is_none() { Some(format!("Action {}: no person has the id '{}'", a.r#type, a.target_npc_id)) }
            else if a.r#type == "killing" && target.as_ref().is_some_and(|t| t.is_alive && !dies_now) {
                Some(format!("Killing of {}: they are alive in the records. Report the death in npc_changes with a quote that names them, or use assault", a.target_name))
            }
            else { None };
        match problem { Some(p) => bad.push(p), None => ok.actions.push(a) }
    }
    Ok((ok, bad))
}

async fn save_chronicle(pool: &SqlitePool, campaign_id: &str, turn_id: &str, c: &Chronicle) -> Result<()> {
    // The player may have moved on since. Only the latest turn says where they are.
    let is_latest: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM turns WHERE campaign_id = ?1
            AND rowid > (SELECT rowid FROM turns WHERE id = ?2))"
    )
    .bind(campaign_id).bind(turn_id).fetch_one(pool).await?;
    let here = player::get_player_by_campaign(pool, campaign_id).await?
        .and_then(|p| p.current_location_id).filter(|_| is_latest);

    for n in &c.new_npcs {
        if world::find_npc_exact(pool, campaign_id, &n.name).await?.is_some() { continue; }
        world::create_npc(pool, campaign_id, n.name.trim(), None, filled(&n.occupation), &n.description, None,
            &n.disposition, here.as_deref().filter(|_| n.is_with_player), filled(&n.role)).await?;
    }
    for n in &c.npc_changes {
        world::update_npc(pool, campaign_id, &n.npc_id, NpcChange {
            disposition: Some(n.disposition.as_str()).filter(|d| *d != "unchanged"),
            is_alive: n.died.then_some(false),
            turn_id: Some(turn_id),
            source: "chronicler",
            ..Default::default()
        }).await?;
    }
    for q in &c.new_quests {
        quests::create(pool, campaign_id, &q.kind, &q.title, &q.description, filled(&q.giver_npc_id),
            Some(turn_id), "chronicler").await?;
    }
    for q in &c.quest_updates {
        let changed = quests::set_status(pool, campaign_id, &q.quest_id, &q.status, &q.note, Some(turn_id), "chronicler").await?;
        let Some(quest) = quests::get(pool, campaign_id, &q.quest_id).await?.filter(|_| changed) else { continue };
        let event_type = match (q.status.as_str(), quest.kind.as_str()) {
            ("completed", "quest") => "quest_completed",
            ("failed", "promise" | "debt") => "broken_promise",
            _ => continue,
        };
        let description = format!("{}: {}", quest.title, q.note);
        actions::record(pool, campaign_id, NewAction {
            event_type,
            target_npc_id: quest.giver_npc_id.as_deref(),
            deliberate: true, succeeded: true, witnessed: true,
            description: &description, quote: Some(&q.quote), turn_id: Some(turn_id), source: "chronicler",
            ..Default::default()
        }).await?;
    }
    for f in &c.facts {
        // People created above have no id in the model's answer yet.
        let found = if f.subject_type == "npc" && f.subject_id.is_empty() {
            world::find_npc_exact(pool, campaign_id, &f.subject_name).await?.map(|n| n.id)
        } else { None };
        let mut fact = NewFact::new("chronicler", &f.subject_type, filled(&f.subject_id).or(found.as_deref()), &f.subject_name, &f.content);
        fact.importance = f.importance.clamp(1, 3);
        fact.known_to_player = f.known_to_player;
        fact.turn_id = Some(turn_id);
        fact.quote = Some(&f.quote);
        fact.supersedes = Some(f.supersedes).filter(|id| *id != 0);
        memory::record(pool, campaign_id, fact).await?;
    }
    for a in &c.actions {
        if a.r#type == "unclear" {
            tracing::info!("Unclear action, not scored: {}", a.description);
            continue;
        }
        let found = if a.target_npc_id.is_empty() {
            world::find_npc_exact(pool, campaign_id, &a.target_name).await?.map(|n| n.id)
        } else { Some(a.target_npc_id.clone()) };
        actions::record(pool, campaign_id, NewAction {
            event_type: &a.r#type,
            target_npc_id: found.as_deref(),
            target_name: filled(&a.target_name),
            deliberate: a.deliberate, succeeded: a.succeeded, witnessed: a.witnessed,
            provoked: a.provoked, was_hostile: a.target_was_hostile, scale: a.scale,
            description: &a.description, quote: Some(&a.quote), turn_id: Some(turn_id), source: "chronicler",
        }).await?;
    }
    Ok(())
}

async fn subject_exists(pool: &SqlitePool, campaign_id: &str, kind: &str, id: &str) -> Result<bool> {
    let table = match kind {
        "npc" => "npcs", "location" => "locations", "player" => "players",
        "item" => "items", "quest" => "quests",
        _ => return Ok(false),   // factions and the world have no records of their own
    };
    let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE id = ? AND campaign_id = ?"))
        .bind(id).bind(campaign_id).fetch_one(pool).await?;
    Ok(count > 0)
}

fn filled(s: &str) -> Option<&str> {
    Some(s.trim()).filter(|s| !s.is_empty())
}

/// Text without the differences that do not matter when matching a quote.
fn plain(s: &str) -> String {
    s.replace(['\u{2018}', '\u{2019}'], "'").replace(['\u{201C}', '\u{201D}'], "\"").replace(['\u{2013}', '\u{2014}'], "-")
        .replace('\u{2026}', "...").to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a quote uses someone's name, or at least one distinctive word of it.
fn names(name: &str, quote: &str) -> bool {
    let quote = plain(quote);
    plain(name).split(' ').any(|w| w.chars().count() >= 3 && !packet::GENERIC.contains(&w)
        && quote.split(|c: char| !c.is_alphanumeric()).any(|q| q == w))
        || quote.contains(&plain(name))
}

fn bullets(lines: &[String]) -> String {
    lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
}

// ─── Consequence engine ───────────────────────────────────────────────────────

const ENGINE: &str = "You decide how a fantasy world reacts to something the player did. You do not write the story. You return a \
short list of consequences, and the game applies them.

- Return 0 to 4 consequences that follow naturally from this event. Fewer is better. An empty list is right when nobody \
would know or care.
- Only people who saw it, were told, or would find out can react. If nobody saw it, use only effects that do not depend on \
knowing who did it, such as a missing merchant making goods scarce.
- Mix speeds: something now, something in a few days. delay_days is 0 for at once, up to 14. length_days is how long it \
lasts, 1 to 30.
- Match the size to the event. Good deeds have good consequences.
- Do not repeat consequences that are already waiting or running.

Effects:
- story: something that will come up in the story, such as a rumor, a visitor, a reward or a grudge.
- price_change: prices in this town change. amount is the percent, from -50 to 50.
- shortage: goods are missing from shops in this town. amount is the percent of stock missing, up to 75.
- disposition_change: a person's attitude changes. Give npc_id and disposition.
- investigation: guards or someone else look into a crime that was witnessed. The game moves it on day by day until they \
confront the player.

description is one or two sentences for the storyteller: who does what, and why. Use amount 0, an empty npc_id and \
disposition \"unchanged\" when they do not apply.";

#[derive(Debug, Deserialize)]
struct Reaction { consequences: Vec<ConsequenceEntry> }

#[derive(Debug, Deserialize)]
struct ConsequenceEntry {
    effect: String, npc_id: String, amount: i64, disposition: String, description: String,
    delay_days: i64, length_days: i64,
}

async fn consequence(pool: &SqlitePool, llm: &LlmClient, job: &Job) -> Result<()> {
    let campaign_id = job.campaign_id.as_str();
    let event = actions::get(pool, &job.ref_id).await?.ok_or_else(|| anyhow!("The action no longer exists"))?;

    let mut about = format!("THE EVENT\n{}: {}\nDeliberate: {}. Succeeded: {}. Seen by others: {}. The target attacked first: {}. Weight: {} ({})\n",
        event.event_type, event.description, event.deliberate, event.succeeded, event.witnessed, event.provoked,
        event.score.unwrap_or(0), event.score_detail.as_deref().unwrap_or(""));
    if let Some(quote) = &event.quote { let _ = writeln!(about, "From the story: \"{quote}\""); }
    if let Some(id) = &event.target_npc_id {
        if let Some(n) = world::get_npc(pool, id).await? {
            let _ = writeln!(about, "\nTHE OTHER PERSON\n{} [{}], {}, {}, {}. {}", n.name, n.id,
                n.occupation.as_deref().or(n.role.as_deref()).unwrap_or("no known occupation"), n.disposition,
                if n.is_alive { "alive" } else { "dead" }, n.description);
        }
        for f in memory::about(pool, campaign_id, id, 8).await? { let _ = writeln!(about, "- {}", f.content); }
    }
    if let Some(id) = &event.location_id {
        if let Some(l) = world::get_location(pool, id).await? {
            let _ = writeln!(about, "\nTHE TOWN\n{}. {}", l.name, l.description);
        }
        about.push_str("People there:\n");
        for n in world::npcs_in_settlement(pool, campaign_id, id).await?.into_iter().filter(|n| n.is_alive).take(25) {
            let _ = writeln!(about, "- {} [{}], {}, {}", n.name, n.id,
                n.occupation.as_deref().or(n.role.as_deref()).unwrap_or("no known occupation"), n.disposition);
        }
    }
    about.push_str("\nALREADY WAITING OR RUNNING\n");
    for c in consequences::unfinished(pool, campaign_id).await? {
        let _ = writeln!(about, "- {}: {}", c.effect_type, c.description);
    }

    let (text, number) = (json!({"type": "string"}), json!({"type": "integer"}));
    let schema = object(json!({"consequences": list(json!({
        "effect": {"type": "string", "enum": consequences::EFFECTS}, "npc_id": text, "amount": number,
        "disposition": {"type": "string", "enum": DISPOSITIONS.iter().copied().chain(["unchanged"]).collect::<Vec<_>>()},
        "description": text, "delay_days": number, "length_days": number,
    }))}));

    let mut messages = vec![user(&about)];
    let mut corrected = false;
    loop {
        let (value, reply) = llm.background_json(ENGINE, &messages, schema.clone()).await?;
        let reaction: Reaction = serde_json::from_value(value)?;
        let tx = Tx::start(pool).await?;
        let mut problems = vec![];
        for c in reaction.consequences.iter().take(consequences::MAX_PER_EVENT) {
            if let Err(e) = consequences::add(tx.pool(), campaign_id, &event, Proposal {
                effect_type: &c.effect, npc_id: filled(&c.npc_id), amount: c.amount,
                disposition: Some(c.disposition.as_str()).filter(|d| *d != "unchanged"),
                description: &c.description, delay_days: c.delay_days, length_days: c.length_days,
            }).await {
                problems.push(format!("{}: {e:#}", c.effect));
            }
        }
        if !problems.is_empty() && !corrected {
            tx.rollback().await?;
            corrected = true;
            messages.push(json!({"role": "assistant", "content": reply.content}));
            messages.push(user(&format!("Some consequences were rejected:\n{}\n\nReturn the whole list again with those \
                fixed or left out.", bullets(&problems))));
            continue;
        }
        actions::set_status(tx.pool(), &event.id, "processed").await?;
        consequences::release_due(tx.pool(), campaign_id).await?;
        jobs::finish(tx.pool(), job.id, (!problems.is_empty()).then(|| format!("Rejected: {}", problems.join("; "))).as_deref()).await?;
        return tx.commit().await;
    }
}

// ─── Archivist ────────────────────────────────────────────────────────────────

const ARCHIVIST: &str = "You write chapter summaries for a long fantasy campaign. The storyteller will read them months later to \
remember what happened.

- summary: 120 to 250 words, past tense, in order. Keep names, places, decisions, promises, debts, secrets, deaths and \
unresolved threads. Leave out dice, prices and scenery.
- headline: one sentence of at most 25 words that says what happened, with names.
- Write only what the text says.";

async fn archive(pool: &SqlitePool, llm: &LlmClient, job: &Job) -> Result<()> {
    let campaign_id = job.campaign_id.as_str();
    let upto: i64 = job.ref_id.rsplit(':').next().and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow!("Bad archive job '{}'", job.ref_id))?;
    let previous = memory::chapters(pool, campaign_id).await?.pop();
    let from = previous.as_ref().map_or(0, |c| c.last_message);
    let lines: Vec<_> = campaign::story_after(pool, campaign_id, from).await?
        .into_iter().filter(|l| l.position <= upto).collect();
    let Some(last) = lines.last() else {
        return jobs::finish(pool, job.id, Some("Nothing left to summarize")).await;
    };

    let mut text = String::new();
    if let Some(p) = &previous { let _ = writeln!(text, "THE CHAPTER BEFORE, for context only\n{}\n", p.summary); }
    text.push_str("SUMMARIZE THIS CHAPTER\n");
    for l in &lines {
        let _ = writeln!(text, "{}: {}\n", if l.role == "user" { "Player" } else { "Storyteller" }, l.content);
    }
    let schema = object(json!({"headline": {"type": "string"}, "summary": {"type": "string"}}));
    let (value, _) = llm.background_json(ARCHIVIST, &[user(&text)], schema).await?;
    let (Some(headline), Some(summary)) = (value["headline"].as_str().and_then(filled), value["summary"].as_str().and_then(filled))
        else { bail!("The archivist returned an empty chapter") };

    let tx = Tx::start(pool).await?;
    memory::add_chapter(tx.pool(), campaign_id, &last.session_id, headline, summary, last.position).await?;
    jobs::finish(tx.pool(), job.id, None).await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_match_despite_typography() {
        assert_eq!(plain("\u{201C}It\u{2019}s  Mine\u{201D}"), "\"it's mine\"");
        assert!(names("Mira Thornfield", "Mira falls to the floor"));
        assert!(!names("Captain Holt", "the captain falls"));
    }

    #[test]
    fn schemas_list_every_property() {
        fn walk(v: &Value) {
            if v["type"] == "object" {
                assert_eq!(v["additionalProperties"], false);
                assert_eq!(v["required"].as_array().unwrap().len(), v["properties"].as_object().unwrap().len());
                v["properties"].as_object().unwrap().values().for_each(walk);
            }
            if v["type"] == "array" { walk(&v["items"]); }
        }
        walk(&chronicle_schema());
    }
}
