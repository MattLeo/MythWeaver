//! The scene packet: everything the storyteller needs to know this turn,
//! gathered by code. Recall must not depend on the model deciding to look.

use anyhow::Result;
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::fmt::Write;

use crate::db::{
    campaign, companions, consequences::{self, LAST_STAGE}, items, memory::{self, Fact}, quests, time,
    world::{self, Alias},
};
use crate::models::{Npc, Player};

const FACTS_PER_PERSON: i64 = 5;
const SEARCH_RESULTS: usize = 8;
const FULL_CHAPTERS: usize = 2;
/// Older chapters appear as one line each, up to this many.
const CHAPTER_LINES: usize = 30;

pub async fn build(pool: &SqlitePool, player: &Player, player_input: &str) -> Result<String> {
    let campaign_id = player.campaign_id.as_str();
    let mut out = String::from("SCENE PACKET\n\n");
    let mut shown: HashSet<i64> = HashSet::new();

    character(&mut out, player);
    if let Some(t) = time::get_campaign_time(pool, campaign_id).await? {
        let _ = writeln!(out, "TIME: {} of day {}, {}\n", t.time_of_day.replace('_', " "), t.current_day, t.season);
    }

    // ── Always: where the player is and who is there ──────────────────────────
    let mut present: Vec<Npc> = vec![];
    match &player.current_location_id {
        Some(id) => if let Some(place) = world::get_location(pool, id).await? {
            let _ = writeln!(out, "LOCATION: {} [{}], {}\n{}", place.name, place.id, place.location_type, place.description);
            if let Some(state) = &place.state { let _ = writeln!(out, "Condition: {state}"); }
            if let Some(notes) = &place.notes { let _ = writeln!(out, "Notes: {notes}"); }
            facts(&mut out, &memory::about(pool, campaign_id, id, FACTS_PER_PERSON).await?, &mut shown);
            let exits = world::get_connected_locations(pool, id).await?;
            if !exits.is_empty() {
                let list: Vec<_> = exits.iter().map(|l| format!("{} [{}]", l.name, l.id)).collect();
                let _ = writeln!(out, "Leads to: {}", list.join("; "));
            }
            present = world::get_npcs_at_location(pool, id).await?;
            out.push('\n');
        },
        None => out.push_str("LOCATION: not set. Create the place the player is in, then call move_player.\n\n"),
    }
    if !present.is_empty() {
        out.push_str("PEOPLE HERE\n");
        for npc in &present {
            person(&mut out, npc);
            facts(&mut out, &memory::about(pool, campaign_id, &npc.id, FACTS_PER_PERSON).await?, &mut shown);
        }
        out.push('\n');
    }

    let party = companions::get_active_companions(pool, campaign_id).await?;
    if !party.is_empty() {
        out.push_str("COMPANIONS\n");
        for c in party {
            let _ = writeln!(out, "- {} [{}], {}, {}, HP {}/{}. {}", c.name, c.id, c.companion_type,
                c.disposition, c.current_hp, c.max_hp, c.description);
        }
        out.push('\n');
    }

    let carried = items::get_player_items(pool, &player.id).await?;
    if !carried.is_empty() {
        out.push_str("CARRYING\n");
        for i in carried {
            let _ = writeln!(out, "- {}{} [{}]{}", i.name,
                if i.quantity > 1 { format!(" x{}", i.quantity) } else { String::new() }, i.id,
                if i.is_equipped { ", equipped" } else { "" });
        }
        out.push('\n');
    }

    let open = quests::open(pool, campaign_id).await?;
    if !open.is_empty() {
        out.push_str("OPEN QUESTS, PROMISES AND DEBTS\n");
        for q in open {
            let _ = writeln!(out, "- {} [{}], {}, since day {}. {}", q.title, q.id, q.kind, q.created_day, q.description);
        }
        out.push('\n');
    }

    let effects = consequences::active_at(pool, campaign_id, player.current_location_id.as_deref()).await?;
    if !effects.is_empty() {
        out.push_str("HAPPENING BECAUSE OF THE PLAYER'S ACTIONS\n");
        for c in effects {
            let status = match c.effect_type.as_str() {
                "price_change" => format!("Prices here have changed by {:+}%", c.amount),
                "shortage" => format!("Goods are short here, about {}% of stock is missing", c.amount),
                "investigation" => match c.stage {
                    LAST_STAGE.. => "STAGE A CONFRONTATION NOW: the investigators know it was the player and have come for them".into(),
                    2 => "The investigators have a suspect in mind and are asking about the player".into(),
                    _ => "An investigation has begun and people are being questioned".into(),
                },
                _ => "In the air".into(),
            };
            let _ = writeln!(out, "- [{}] {status}. {}", c.id, c.description);
        }
        out.push('\n');
    }

    // ── By name: people and places the player mentions ────────────────────────
    let here: HashSet<&str> = present.iter().map(|n| n.id.as_str())
        .chain(player.current_location_id.as_deref()).collect();
    let mut mentioned = String::new();
    for alias in mentions(&world::aliases(pool, campaign_id).await?, player_input, 8) {
        if here.contains(alias.entity_id.as_str()) { continue; }
        if alias.entity_type == "npc" {
            let Some(npc) = world::get_npc(pool, &alias.entity_id).await? else { continue };
            person(&mut mentioned, &npc);
            if let Some(at) = &npc.current_location_id {
                if let Some(l) = world::get_location(pool, at).await? {
                    let _ = writeln!(mentioned, "  * Last known to be at {} [{}]", l.name, l.id);
                }
            }
        } else if let Some(l) = world::get_location(pool, &alias.entity_id).await? {
            let _ = writeln!(mentioned, "- {} [{}], {}. {}", l.name, l.id, l.location_type, l.description);
            if let Some(state) = &l.state { let _ = writeln!(mentioned, "  * Condition: {state}"); }
        }
        facts(&mut mentioned, &memory::about(pool, campaign_id, &alias.entity_id, FACTS_PER_PERSON + 3).await?, &mut shown);
    }
    if !mentioned.is_empty() {
        let _ = writeln!(out, "MENTIONED BY THE PLAYER, NOT HERE\n{mentioned}");
    }

    // ── By search: the best matches for what the player said ──────────────────
    let mut related = memory::search(pool, campaign_id, player_input, SEARCH_RESULTS, false).await?;
    related.extend(memory::most_important(pool, campaign_id, 6).await?);
    let mut text = String::new();
    facts(&mut text, &related, &mut shown);
    if !text.is_empty() {
        let _ = writeln!(out, "OTHER RELEVANT FACTS\n{text}");
    }

    // ── The wider arc ─────────────────────────────────────────────────────────
    let chapters = memory::chapters(pool, campaign_id).await?;
    if !chapters.is_empty() {
        out.push_str("THE STORY SO FAR\n");
        let split = chapters.len().saturating_sub(FULL_CHAPTERS);
        for c in &chapters[split.saturating_sub(CHAPTER_LINES)..split] {
            let _ = writeln!(out, "- {}", c.headline);
        }
        for c in &chapters[split..] {
            let _ = writeln!(out, "{}", c.summary);
        }
        out.push('\n');
    }
    if let Some(journal) = campaign::get_story_journal(pool, campaign_id).await?.filter(|j| !j.trim().is_empty()) {
        let _ = writeln!(out, "OLD NOTES (from an earlier version of the game. Everything above is newer and wins.)\n{journal}\n");
    }
    Ok(out)
}

fn character(out: &mut String, p: &Player) {
    let (subject, object, possessive) = p.pronouns();
    let subtype = p.species_subtype.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
    let subclass = p.subclass.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
    let _ = writeln!(out,
        "PLAYER CHARACTER: {}, {} ({subject}/{object}/{possessive})\n\
         {}{subtype} {}{subclass}, level {}. Background: {}\n\
         HP {}/{} | AC {} | XP {} | Proficiency +{}\n\
         STR {} | DEX {} | CON {} | INT {} | WIS {} | CHA {}\n\
         Money: {}pp {}gp {}sp {}cp",
        p.name, p.sex, p.race, p.class, p.level, p.background,
        p.current_hp, p.max_hp, p.armor_class, p.experience, p.proficiency_bonus,
        p.str, p.dex, p.con, p.int, p.wis, p.cha,
        p.platinum, p.gold, p.silver, p.copper);
    if let Some(feat) = &p.background_feat { let _ = writeln!(out, "Background feat: {feat}"); }
    if let Some(story) = &p.backstory { let _ = writeln!(out, "Backstory: {story}"); }
}

fn person(out: &mut String, n: &Npc) {
    let job = n.occupation.as_deref().or(n.role.as_deref()).unwrap_or("no known occupation");
    let _ = write!(out, "- {} [{}], {}{job}, {}{}. {}", n.name, n.id,
        n.race.as_ref().map(|r| format!("{r}, ")).unwrap_or_default(),
        n.disposition, if n.is_alive { "" } else { ", DEAD" }, n.description);
    if let Some(p) = &n.personality { let _ = write!(out, " Personality: {p}"); }
    out.push('\n');
}

fn facts(out: &mut String, facts: &[Fact], shown: &mut HashSet<i64>) {
    for f in facts {
        if !shown.insert(f.id) { continue; }
        let _ = writeln!(out, "  * {}{} (day {})",
            if f.known_to_player { "" } else { "SECRET: " },
            if f.content.contains(&f.subject_name) { f.content.clone() } else { format!("{}: {}", f.subject_name, f.content) },
            f.game_day);
    }
}

/// Name words that do not identify anyone on their own.
pub const GENERIC: [&str; 34] = [
    "the", "old", "young", "captain", "lord", "lady", "sir", "king", "queen", "guard", "master", "mistress",
    "brother", "sister", "father", "mother", "man", "woman", "inn", "tavern", "shop", "market", "town", "city",
    "village", "forest", "road", "gate", "house", "north", "south", "east", "west", "and",
    ];

/// Names used in a text: a whole name, or one distinctive word of it.
pub fn mentions<'a>(aliases: &'a [Alias], text: &str, limit: usize) -> Vec<&'a Alias> {
    let split = |s: &str| -> Vec<String> {
        s.to_lowercase().replace("'s", "").split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let said = split(text);
    let mut found: Vec<&Alias> = vec![];
    for a in aliases {
        let name = split(&a.alias);
        let whole = !name.is_empty() && said.windows(name.len()).any(|w| w == name.as_slice());
        let part = name.iter().any(|w| w.chars().count() >= 3 && !GENERIC.contains(&w.as_str()) && said.contains(w));
        if (whole || part) && !found.iter().any(|f| f.entity_id == a.entity_id) {
            found.push(a);
        }
    }
    found.truncate(limit);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_people_by_part_of_their_name() {
        let alias = |id: &str, name: &str| Alias {
            entity_type: "npc".into(), entity_id: id.into(), alias: name.into(), alias_norm: name.to_lowercase(),
        };
        let all = [alias("1", "Mira Thornfield"), alias("2", "Aldric"), alias("3", "Guard Captain Holt")];
        let ids = |text| mentions(&all, text, 8).iter().map(|a| a.entity_id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("Is Mira's shop open?"), ["1"]);
        assert!(ids("Al, call the guard").is_empty());
        assert_eq!(ids("I look for guard captain holt"), ["3"]);
    }
}
