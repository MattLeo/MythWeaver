use anyhow::{bail, Result};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::db::{
    actions, companions, consequences, fighter, items, memory, player, quests,
    spells as spells_db, time, world,
};
use crate::db::world::Match;
use crate::models::{Player, RestType};

fn parse_i64(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}

/// Text the model sent, or None if it was missing or blank.
fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    text(args, key).ok_or_else(|| anyhow::anyhow!("'{key}' is required"))
}

async fn the_player(pool: &SqlitePool, campaign_id: &str) -> Result<Player> {
    player::get_player_by_campaign(pool, campaign_id).await?
        .ok_or_else(|| anyhow::anyhow!("No player found"))
}

/// Runs one tool. An error goes back to the storyteller marked as a failure, so
/// anything that changed nothing must return one.
pub async fn execute_tool(
    pool: &SqlitePool,
    campaign_id: &str,
    turn_id: &str,
    tool_name: &str,
    args: &Value,
) -> Result<Value> {
    match tool_name {

        // ── World Query ───────────────────────────────────────────────────────
        "query_location" => {
            let name = required(args, "identifier")?;
            match world::find_location(pool, campaign_id, name).await? {
                Match::One(l) => {
                    let npcs = world::get_npcs_at_location(pool, &l.id).await?;
                    let connections = world::get_connected_locations(pool, &l.id).await?;
                    let facts = memory::about(pool, campaign_id, &l.id, 15).await?;
                    Ok(json!({
                        "location": l,
                        "facts": facts,
                        "npcs_present": npcs,
                        "connected_locations": connections.iter().map(|c| json!({
                            "id": c.id, "name": c.name
                        })).collect::<Vec<_>>()
                    }))
                }
                // Not an error: asking whether a place exists is how to start one.
                Match::None => Ok(json!({"found": false, "identifier": name})),
                Match::Several(names) => Ok(json!({"found": false, "did_you_mean": names})),
            }
        }

        "query_npc" => {
            let name = required(args, "identifier")?;
            match world::find_npc(pool, campaign_id, name).await? {
                Match::One(n) => {
                    let facts = memory::about(pool, campaign_id, &n.id, 20).await?;
                    Ok(json!({"npc": n, "facts": facts}))
                }
                Match::None => Ok(json!({"found": false, "identifier": name})),
                Match::Several(names) => Ok(json!({"found": false, "did_you_mean": names})),
            }
        }

        "search_memory" => {
            let past = args["include_past"].as_bool().unwrap_or(false);
            let facts = memory::search(pool, campaign_id, required(args, "query")?, 15, past).await?;
            Ok(json!({"facts": facts, "count": facts.len()}))
        }

        "query_player_state" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let abilities = world::get_abilities(pool, &p.id, "player").await?;
            let all_items = items::get_player_items(pool, &p.id).await?;
            let equipped: Vec<_> = all_items.iter().filter(|i| i.is_equipped).cloned().collect();
            let inventory: Vec<_> = all_items.iter().filter(|i| !i.is_equipped).cloned().collect();
            let active_companions = companions::get_active_companions(pool, campaign_id).await?;
            let current_location = if let Some(loc_id) = &p.current_location_id {
                world::get_location(pool, loc_id).await?
            } else { None };
            let campaign_time = time::get_campaign_time(pool, campaign_id).await?;
            let weapon_masteries = fighter::get_weapon_masteries(pool, &p.id).await?;
            let known_maneuvers = fighter::get_known_maneuvers(pool, &p.id).await?;
            let superiority = if let Some(ref sc) = p.subclass {
                fighter::get_superiority_dice(pool, &p.id, sc).await?
            } else { None };
            Ok(json!({
                "player": p,
                "abilities": abilities,
                "equipped_items": equipped,
                "inventory": inventory,
                "active_companions": active_companions,
                "current_location": current_location,
                "time": campaign_time,
                "weapon_masteries": weapon_masteries,
                "known_maneuvers": known_maneuvers,
                "superiority_dice": superiority,
            }))
        }

        // ── World Write ───────────────────────────────────────────────────────
        "create_location" => {
            let name = required(args, "name")?;
            if !args["confirm_new"].as_bool().unwrap_or(false) {
                match world::find_location(pool, campaign_id, name).await? {
                    Match::One(l) if world::norm(&l.name) == world::norm(name) =>
                        return Ok(json!({"location": l, "message": "This place already exists. Use it."})),
                    Match::One(l) => bail!(
                        "A place called '{}' ({}) already exists. Use its id if it is the same place. If not, call create_location again with confirm_new.",
                        l.name, l.id),
                    Match::Several(names) => bail!(
                        "Similar places exist: {}. Use one of them, or call create_location again with confirm_new.",
                        names.join(", ")),
                    Match::None => {}
                }
            }
            let connect_id = text(args, "connected_to");
            if let Some(id) = connect_id {
                if world::get_location(pool, id).await?.is_none() {
                    bail!("connected_to must be the id of an existing location");
                }
            }
            let loc = world::create_location(
                pool, campaign_id, name,
                args["location_type"].as_str().unwrap_or("area"),
                args["description"].as_str().unwrap_or(""),
                args["notes"].as_str(),
            ).await?;
            if let Some(connect_id) = connect_id {
                world::connect_locations(
                    pool, campaign_id, connect_id, &loc.id,
                    args["travel_notes"].as_str()
                ).await?;
            }
            Ok(json!({"location": loc, "message": "Location created"}))
        }

        "create_npc" => {
            let name = required(args, "name")?;
            if !args["confirm_new"].as_bool().unwrap_or(false) {
                match world::find_npc(pool, campaign_id, name).await? {
                    Match::One(n) if world::norm(&n.name) == world::norm(name) =>
                        return Ok(json!({"npc": n, "message": "This person already exists. Use them."})),
                    Match::One(n) => bail!(
                        "Someone called '{}' ({}) already exists. Use their id if it is the same person. If not, call create_npc again with confirm_new.",
                        n.name, n.id),
                    Match::Several(names) => bail!(
                        "Similar people exist: {}. Use one of them, or call create_npc again with confirm_new.",
                        names.join(", ")),
                    Match::None => {}
                }
            }
            let npc = world::create_npc(
                pool, campaign_id, name,
                args["race"].as_str(),
                args["occupation"].as_str(),
                args["description"].as_str().unwrap_or(""),
                args["personality"].as_str(),
                text(args, "disposition").unwrap_or("neutral"),
                text(args, "location_id"),
                text(args, "role"),
            ).await?;
            Ok(json!({"npc": npc, "message": "NPC created"}))
        }

        "add_world_fact" => {
            let tags = args["tags"].as_array()
                .map(|arr| serde_json::to_string(arr).unwrap_or_default());
            let fact = world::add_world_fact(
                pool, campaign_id,
                args["category"].as_str(),
                args["title"].as_str().unwrap_or(""),
                args["content"].as_str().unwrap_or(""),
                tags.as_deref(),
            ).await?;
            Ok(json!({"fact": fact, "message": "World fact canonized"}))
        }

        // ── World Mutation ────────────────────────────────────────────────────
        "update_npc" => {
            let npc = world::update_npc(pool, campaign_id, required(args, "npc_id")?, world::NpcChange {
                disposition: text(args, "disposition"),
                location_id: text(args, "location_id"),
                is_alive: args["is_alive"].as_bool(),
                note: text(args, "note"),
                alias: text(args, "alias"),
                role: text(args, "role"),
                turn_id: Some(turn_id),
                source: "storyteller",
            }).await?;
            Ok(json!({"message": "NPC updated", "npc": npc}))
        }

        "update_location" => {
            let loc = world::update_location(pool, campaign_id, required(args, "location_id")?,
                text(args, "description"),
                text(args, "state"),
                text(args, "note"),
                Some(turn_id),
            ).await?;
            Ok(json!({"message": "Location updated", "location": loc}))
        }

        // ── Quests ────────────────────────────────────────────────────────────
        "create_quest" => {
            let quest = quests::create(
                pool, campaign_id,
                required(args, "kind")?, required(args, "title")?,
                args["description"].as_str().unwrap_or(""),
                text(args, "giver_npc_id"), Some(turn_id), "storyteller",
            ).await?;
            Ok(json!({"quest": quest}))
        }

        "update_quest" => {
            let (id, status) = (required(args, "quest_id")?, required(args, "status")?);
            let note = args["note"].as_str().unwrap_or("");
            let changed = quests::set_status(pool, campaign_id, id, status, note, Some(turn_id), "storyteller").await?;
            if changed && status == "completed" {
                let title = quests::get(pool, campaign_id, id).await?.map(|q| q.title).unwrap_or_default();
                actions::record(pool, campaign_id, actions::NewAction {
                    event_type: "quest_completed",
                    deliberate: true, succeeded: true, witnessed: true,
                    description: &format!("The player completed \"{title}\". {note}"),
                    turn_id: Some(turn_id), source: "code",
                    ..Default::default()
                }).await?;
            }
            Ok(json!({"message": "Quest updated", "status": status}))
        }

        "resolve_consequence" => {
            consequences::resolve(
                pool, campaign_id, required(args, "consequence_id")?, required(args, "outcome")?,
            ).await?;
            Ok(json!({"message": "Consequence ended"}))
        }

        "move_player" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let loc_id = args["location_id"].as_str().unwrap_or("");
            let loc = world::get_location(pool, loc_id).await?;
            if loc.is_none() {
                bail!("No location has the id '{loc_id}'. Use an id from the scene packet, query_location or create_location.");
            }
            player::update_player_location(pool, &p.id, loc_id).await?;
            consequences::release_due(pool, campaign_id).await?;
            Ok(json!({"message": "Player moved", "new_location": loc}))
        }

        "update_currency" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let delta_pp = parse_i64(&args["platinum"]);
            let delta_gp = parse_i64(&args["gold"]);
            let delta_sp = parse_i64(&args["silver"]);
            let delta_cp = parse_i64(&args["copper"]);
            let has = p.platinum * 1000 + p.gold * 100 + p.silver * 10 + p.copper;
            let change = delta_pp * 1000 + delta_gp * 100 + delta_sp * 10 + delta_cp;
            if has + change < 0 {
                bail!("The player cannot afford that. They have {}pp {}gp {}sp {}cp.",
                    p.platinum, p.gold, p.silver, p.copper);
            }
            let (new_pp, new_gp, new_sp, new_cp) = player::update_currency(
                pool, &p.id, delta_pp, delta_gp, delta_sp, delta_cp
            ).await?;
            Ok(json!({
                "message": "Currency updated",
                "reason": args["reason"],
                "new_balance": {
                    "platinum": new_pp,
                    "gold": new_gp,
                    "silver": new_sp,
                    "copper": new_cp
                }
            }))
        }

        // ── Items ─────────────────────────────────────────────────────────────
        "create_item" => {
            let item = items::create_item(pool, campaign_id, args).await?;
            Ok(json!({"item": item, "message": "Item created"}))
        }

        "give_item" => {
            let p = the_player(pool, campaign_id).await?;
            let item_id = required(args, "item_id")?;
            let from = match text(args, "from_npc_id") {
                Some(id) => Some(world::get_npc(pool, id).await?
                    .ok_or_else(|| anyhow::anyhow!("No NPC has the id '{id}'"))?),
                None => None,
            };
            items::give_item(pool, item_id, "player", &p.id).await?;
            let how = text(args, "how").unwrap_or("found");
            items::set_origin(pool, item_id, how, from.as_ref().map(|n| n.id.as_str())).await?;
            if how == "stolen" {
                let item = items::get_owned(pool, item_id, &p.id).await?;
                actions::record(pool, campaign_id, actions::NewAction {
                    event_type: "theft",
                    target_npc_id: from.as_ref().map(|n| n.id.as_str()),
                    target_name: from.as_ref().map(|n| n.name.as_str()),
                    was_hostile: from.as_ref().is_some_and(|n| n.disposition == "hostile"),
                    deliberate: true, succeeded: true,
                    scale: match item.rarity.as_str() { "common" => 1, "uncommon" => 2, _ => 3 },
                    description: &format!("The player stole {}{}.", item.name,
                        from.as_ref().map(|n| format!(" from {}", n.name)).unwrap_or_default()),
                    turn_id: Some(turn_id), source: "code",
                    ..Default::default()
                }).await?;
            }
            Ok(json!({"message": "Item given to player", "item_id": item_id}))
        }

        "remove_item" => {
            let p = the_player(pool, campaign_id).await?;
            let item = items::get_owned(pool, required(args, "item_id")?, &p.id).await?;
            items::remove_item(pool, &item.id, parse_i64(&args["quantity"]).max(1)).await?;
            Ok(json!({"message": "Item removed", "item": item.name}))
        }

        "equip_item" => {
            let p = the_player(pool, campaign_id).await?;
            let item = items::get_owned(pool, required(args, "item_id")?, &p.id).await?;
            items::equip_item(pool, &item.id, required(args, "slot")?, &p.id).await?;
            let new_ac = items::recalculate_ac(pool, &p.id).await?;
            Ok(json!({"message": "Item equipped", "new_ac": new_ac}))
        }

        "unequip_item" => {
            let p = the_player(pool, campaign_id).await?;
            let item = items::get_owned(pool, required(args, "item_id")?, &p.id).await?;
            items::unequip_item(pool, &item.id).await?;
            let new_ac = items::recalculate_ac(pool, &p.id).await?;
            Ok(json!({"message": "Item unequipped", "new_ac": new_ac}))
        }

        "use_item" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let item_id = required(args, "item_id")?;
            let item = items::get_owned(pool, item_id, &p.id).await?;
            if item.item_type == "consumable" {
                let effects = items::get_item_effects(pool, item_id).await?;
                let mut result = json!({"item_used": item.name});
                for effect in &effects {
                    if effect.effect_type == "healing" {
                        let heal = effect.value.unwrap_or(4);
                        let new_hp = (p.current_hp + heal).min(p.max_hp);
                        player::update_player_hp(pool, &p.id, new_hp).await?;
                        result["healing_applied"] = json!(heal);
                        result["new_hp"] = json!(new_hp);
                    }
                }
                items::remove_item(pool, item_id, 1).await?;
                Ok(result)
            } else {
                Ok(json!({"message": "Item used", "item": item.name}))
            }
        }

        "query_items" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let all_items = items::get_player_items(pool, &p.id).await?;
            let equipped: Vec<_> = all_items.iter().filter(|i| i.is_equipped).cloned().collect();
            let inventory: Vec<_> = all_items.iter().filter(|i| !i.is_equipped).cloned().collect();
            Ok(json!({"equipped": equipped, "inventory": inventory}))
        }

        // ── Shopping ──────────────────────────────────────────────────────────

        "open_shop" => {
            let shop_name = args["shop_name"].as_str().unwrap_or("Shop");
            let shop_type = args["shop_type"].as_str().unwrap_or("general");
            let merchant_npc_id = args["merchant_npc_id"].as_str();

            let raw_items = match args["items"].as_array() {
                Some(arr) => arr.clone(),
                None => serde_json::from_str::<Vec<Value>>(
                    args["items"].as_str().unwrap_or("[]")
                ).unwrap_or_default(),
            };

            if raw_items.is_empty() {
                bail!("open_shop needs a list of items to sell");
            }

            crate::db::shop::open_shop(
                pool, campaign_id, shop_name, shop_type, merchant_npc_id, raw_items
            ).await
        }

        // ── Mechanical ────────────────────────────────────────────────────────
        
        "apply_healing" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let amount = parse_i64(&args["amount"]);
            let new_hp = (p.current_hp + amount).min(p.max_hp);
            player::update_player_hp(pool, &p.id, new_hp).await?;
            Ok(json!({"healing_applied": amount, "new_hp": new_hp, "max_hp": p.max_hp}))
        }

        // ── Companions ────────────────────────────────────────────────────────
        "create_companion" => {
            let companion = companions::create_companion(pool, campaign_id, args).await?;
            Ok(json!({"companion": companion, "message": "Companion created"}))
        }

        "query_companions" => {
            let all = companions::get_active_companions(pool, campaign_id).await?;
            Ok(json!({"companions": all}))
        }

        "update_companion" => {
            let companion_id = args["companion_id"].as_str().unwrap_or("");
            companions::update_companion(pool, companion_id, args).await?;
            Ok(json!({"message": "Companion updated"}))
        }

        "move_companion" => {
            let companion_id = args["companion_id"].as_str().unwrap_or("");
            let loc_id = args["location_id"].as_str().unwrap_or("");
            companions::update_companion(pool, companion_id, &json!({"location_id": loc_id})).await?;
            Ok(json!({"message": "Companion moved"}))
        }

        // ── Progression ───────────────────────────────────────────────────────
        "award_experience" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let amount = parse_i64(&args["amount"]);
            let new_xp = p.experience + amount;
            player::update_player_xp(pool, &p.id, new_xp).await?;
            let threshold = Player::xp_threshold(p.level);
            let level_up_available = new_xp >= threshold && p.level < 20;
            Ok(json!({
                "xp_awarded": amount,
                "new_total": new_xp,
                "level_up_available": level_up_available,
                "xp_to_next_level": if level_up_available { 0 } else { threshold - new_xp }
            }))
        }

        // ── Abilities ─────────────────────────────────────────────────────────
        "query_abilities" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let abilities = world::get_abilities(pool, &p.id, "player").await?;
            Ok(json!({"abilities": abilities}))
        }

        "use_ability" => {
            let ability_id = args["ability_id"].as_str().unwrap_or("");
            let uses = parse_i64(&args["uses"]).max(1);
            let remaining = world::use_ability(pool, ability_id, uses).await?;
            Ok(json!({"remaining_uses": remaining}))
        }

        "rest" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let rest = RestType::parse(required(args, "rest_type")?)
                .ok_or_else(|| anyhow::anyhow!("rest_type must be 'short' or 'long'"))?;

            world::refresh_abilities(pool, &p.id, "player", rest).await?;

            let active = companions::get_active_companions(pool, campaign_id).await?;
            for companion in &active {
                world::refresh_abilities(pool, &companion.id, "companion", rest).await?;
            }

            if let Some(ref sc) = p.subclass {
                match sc.as_str() {
                    "Battle Master" => {
                        fighter::restore_superiority_dice(pool, &p.id, "Battle Master").await?;
                    }
                    "Psi Warrior" => {
                        if rest == RestType::Long {
                            fighter::restore_superiority_dice(pool, &p.id, "Psi Warrior").await?;
                        } else {
                            sqlx::query(
                                "UPDATE superiority_dice SET current_dice = MIN(current_dice + 1, max_dice)
                                 WHERE player_id = ? AND pool_name = 'Psi Warrior'"
                            )
                            .bind(&p.id)
                            .execute(pool)
                            .await?;
                        }
                    }
                    _ => {}
                }
            }

            if rest == RestType::Long {
                player::update_player_hp(pool, &p.id, p.max_hp).await?;
                player::update_death_saves(pool, &p.id, 0, 0, true, false).await?;
                spells_db::restore_all_spell_slots(pool, &p.id).await?;
                let _ = spells_db::drop_concentration(pool, &p.id).await;
                if p.indomitable_max > 0 {
                    sqlx::query(
                        "UPDATE players SET indomitable_uses = indomitable_max WHERE id = ?"
                    )
                    .bind(&p.id)
                    .execute(pool)
                    .await?;
                }
                time::advance_time(pool, campaign_id, rest.steps(), "long rest").await?;
                Ok(json!({
                    "message": "Long rest complete",
                    "hp_restored": p.max_hp - p.current_hp,
                    "new_hp": p.max_hp,
                    "abilities_refreshed": "all"
                }))
            } else {

                if p.class == "Barbarian" {
                    sqlx::query(
                        "UPDATE abilities
                        SET current_uses = MIN(current_uses + 1, max_uses)
                        WHERE owner_id = ? AND name = 'Rage'"
                    )
                    .bind(&p.id)
                    .execute(pool)
                    .await?;
                }

                if p.class == "Druid" {
                    sqlx::query(
                        "UPDATE abilities
                        SET current_uses = MIN(current_uses + 1, max_uses)
                        WHERE owner_id = ? AND name = 'Wild Shape'"
                    )
                    .bind(&p.id)
                    .execute(pool)
                    .await?;
                }

                time::advance_time(pool, campaign_id, rest.steps(), "short rest").await?;
                Ok(json!({
                    "message": "Short rest complete",
                    "abilities_refreshed": "short_rest only"
                }))
            }
        }

        // ── Death saves ───────────────────────────────────────────────────────
        "roll_death_save" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let success = args["success"].as_bool().unwrap_or(false);
            let nat_20 = args["natural_20"].as_bool().unwrap_or(false);

            if nat_20 {
                player::update_player_hp(pool, &p.id, 1).await?;
                player::update_death_saves(pool, &p.id, 0, 0, true, false).await?;
                return Ok(json!({"result": "Natural 20! Player regains 1 HP and stabilizes"}));
            }

            let (new_successes, new_failures) = if success {
                (p.death_save_successes + 1, p.death_save_failures)
            } else {
                (p.death_save_successes, p.death_save_failures + 1)
            };

            let is_stable = new_successes >= 3;
            let is_dead = new_failures >= 3;
            player::update_death_saves(pool, &p.id, new_successes, new_failures, is_stable, is_dead).await?;

            Ok(json!({
                "successes": new_successes,
                "failures": new_failures,
                "stable": is_stable,
                "dead": is_dead
            }))
        }

        "stabilize_player" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let heal = parse_i64(&args["healing_amount"]).max(1);
            let new_hp = (p.current_hp + heal).min(p.max_hp).max(1);
            player::update_player_hp(pool, &p.id, new_hp).await?;
            player::update_death_saves(pool, &p.id, 0, 0, true, false).await?;
            Ok(json!({"message": "Player stabilized", "new_hp": new_hp}))
        }

        // ── Time ──────────────────────────────────────────────────────────────
        "advance_time" => {
            let steps = parse_i64(&args["steps"]).max(1);
            let reason = args["reason"].as_str().unwrap_or("");
            let new_time = time::advance_time(pool, campaign_id, steps, reason).await?;
            Ok(json!(new_time))
        }

        // ── Combat ────────────────────────────────────────────────────────────
        "start_combat" => {
            if let Ok(Some(_)) = crate::db::combat::get_active_encounter(pool, campaign_id).await {
                bail!("Combat is already under way. End your reply with [STATE:combat].");
            }
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;

            let raw_enemies = match args["enemies"].as_array() {
                Some(arr) => arr.clone(),
                None => serde_json::from_str::<Vec<Value>>(
                    args["enemies"].as_str().unwrap_or("[]")
                ).unwrap_or_default(),
            };

            let raw_allies = match args["allies"].as_array() {
                Some(arr) => arr.clone(),
                None => vec![],
            };

            if raw_enemies.is_empty() {
                bail!("start_combat needs at least one enemy");
            }

            crate::db::combat::start_combat(pool, campaign_id, &p, raw_enemies, raw_allies,
                text(args, "started_by")).await
        }

        // ── Fighter ───────────────────────────────────────────────────────────
        "change_weapon_mastery" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            fighter::change_weapon_mastery(
                pool, &p.id,
                args["old_weapon"].as_str().unwrap_or(""),
                args["new_weapon"].as_str().unwrap_or(""),
                args["new_property"].as_str().unwrap_or(""),
            ).await?;
            Ok(json!({"message": "Weapon mastery updated"}))
        }

        "query_weapon_masteries" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let masteries = fighter::get_weapon_masteries(pool, &p.id).await?;
            Ok(json!({"weapon_masteries": masteries}))
        }

        "query_superiority_dice" => {
            let p = player::get_player_by_campaign(pool, campaign_id).await?
                .ok_or_else(|| anyhow::anyhow!("No player found"))?;
            let pool_name = p.subclass.as_deref().unwrap_or("Battle Master");
            let dice = fighter::get_superiority_dice(pool, &p.id, pool_name).await?;
            Ok(json!({"superiority_dice": dice}))
        }

        _ => bail!("There is no tool called '{tool_name}'"),
    }
}
