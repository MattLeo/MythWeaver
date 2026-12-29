//! A stand-in for the Anthropic API that needs no key and costs nothing. It
//! answers slash commands typed into the game, so every screen can be reached
//! on demand. See the README for how to start it. The tests use it too.
//!
//!   /shop                    open a shop
//!   /combat                  start a fight with a goblin
//!   /roll stealth 12         ask for a dice roll
//!   /tool create_npc {...}   call any tool with the given JSON
//!   /action theft ...        have the chronicler report an action
//!   /say ...                 repeat the text as the storyteller
//!   /fail                    answer with an API error

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct Fake {
    /// Replies to give before falling back to the commands, first one first.
    /// Each is a list of content blocks. Storyteller and background are separate.
    pub story: Mutex<VecDeque<Value>>,
    pub background: Mutex<VecDeque<Value>>,
    /// Every request received, oldest first.
    pub requests: Mutex<Vec<Value>>,
}

pub fn router(fake: Arc<Fake>) -> Router {
    Router::new().route("/v1/messages", post(answer)).with_state(fake)
}

pub fn text(s: &str) -> Value {
    json!({"type": "text", "text": s})
}

pub fn tool(name: &str, input: Value) -> Value {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({"type": "tool_use", "id": format!("toolu_fake_{n}"), "name": name, "input": input})
}

async fn answer(State(fake): State<Arc<Fake>>, Json(request): Json<Value>) -> impl IntoResponse {
    fake.requests.lock().unwrap().push(request.clone());
    let background = !request["output_config"].is_null();
    let queue = if background { &fake.background } else { &fake.story };
    let scripted = queue.lock().unwrap().pop_front();
    let content = match scripted {
        Some(reply) => reply,
        None if background => background_reply(&request),
        None => story_reply(&request),
    };
    if content.is_null() {
        return (StatusCode::BAD_REQUEST, Json(json!({
            "type": "error", "error": {"type": "invalid_request_error", "message": "The fake model was told to fail"}
        })));
    }
    let calls = content.as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_use"));
    (StatusCode::OK, Json(json!({
        "id": "msg_fake", "type": "message", "role": "assistant", "model": request["model"],
        "content": content,
        "stop_reason": if calls { "tool_use" } else { "end_turn" },
        "usage": {"input_tokens": 0, "output_tokens": 0},
    })))
}

fn story_reply(request: &Value) -> Value {
    let last = request["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or_default();
    let blocks = last["content"].as_array().cloned().unwrap_or_default();

    let results: Vec<&str> = blocks.iter().filter(|b| b["type"] == "tool_result")
        .filter_map(|b| b["content"].as_str()).collect();
    if !results.is_empty() {
        return json!([text(&format!("The game answered: {}\n\n[STATE:exploration]", results.join("\n")))]);
    }

    let said = blocks.last().and_then(|b| b["text"].as_str()).unwrap_or("");
    let said = said.strip_prefix("THE PLAYER\n").unwrap_or(said).trim();
    let (command, rest) = said.split_once(' ').unwrap_or((said, ""));
    match command {
        "/shop" => json!([tool("open_shop", json!({
            "shop_name": "The Test Shelf", "shop_type": "general",
            "items": [
                {"name": "Dagger", "description": "A plain blade.", "item_type": "weapon", "price_gp": 2, "quantity": 3,
                 "damage_die": "d4", "damage_type": "piercing", "weapon_range": "melee"},
                {"name": "Potion of Healing", "description": "It is red.", "item_type": "consumable", "price_gp": 50, "quantity": 2},
                {"name": "Rope", "description": "Fifty feet of it.", "item_type": "wondrous", "price_gp": 1, "quantity": 5}
            ]
        }))]),
        "/combat" => json!([tool("start_combat", json!({
            "started_by": "enemy",
            "enemies": [{
                "enemy_name": "Goblin", "enemy_description": "Small and angry.", "enemy_type": "humanoid_basic",
                "enemy_hp": 7, "enemy_ac": 12, "enemy_attack_bonus": 3, "enemy_damage_die": "d6",
                "enemy_damage_bonus": 1, "enemy_damage_type": "slashing", "enemy_weapon_name": "scimitar"
            }]
        }))]),
        "/roll" => {
            let (skill, dc) = rest.rsplit_once(' ').unwrap_or((rest, "12"));
            json!([text("You steady yourself."), tool("request_roll", json!({
                "die": "d20", "skill": if skill.is_empty() { "Perception" } else { skill },
                "dc": dc.parse::<i64>().unwrap_or(12), "reason": "The fake storyteller wants a roll"
            }))])
        }
        "/tool" => {
            let (name, input) = rest.split_once(' ').unwrap_or((rest, "{}"));
            match serde_json::from_str::<Value>(input) {
                Ok(input) => json!([tool(name, input)]),
                Err(e) => json!([text(&format!("That is not valid JSON: {e}\n\n[STATE:exploration]"))]),
            }
        }
        "/say" => json!([text(rest)]),
        "/fail" => Value::Null,
        _ => json!([text(&format!("The fake storyteller heard: {said}\n\n[STATE:exploration]"))]),
    }
}

fn background_reply(request: &Value) -> Value {
    let wants = &request["output_config"]["format"]["schema"]["properties"];
    let story = request["messages"][0]["content"][0]["text"].as_str().unwrap_or("");
    let answer = if !wants["consequences"].is_null() {
        let entry = |effect: &str, amount: i64, description: &str| json!({
            "effect": effect, "npc_id": "", "amount": amount, "disposition": "unchanged",
            "description": description, "delay_days": 0, "length_days": 7,
        });
        json!({"consequences": [
            entry("price_change", 20, "Merchants raise their prices out of fear."),
            entry("story", 0, "People lower their voices when the player walks by."),
        ]})
    } else if !wants["summary"].is_null() {
        json!({"headline": "A chapter of the test campaign.", "summary": "The player tested the game, and the game held."})
    } else {
        let mut record = json!({"facts": [], "new_npcs": [], "npc_changes": [], "quest_updates": [], "new_quests": [], "actions": []});
        let line = story.lines().find_map(|l| l.strip_prefix("Player: /action "));
        if let Some((kind, description)) = line.and_then(|l| l.split_once(' ')) {
            record["actions"] = json!([{
                "type": kind, "target_npc_id": "", "target_name": "", "description": description,
                "deliberate": true, "succeeded": true, "witnessed": true, "provoked": false,
                "target_was_hostile": false, "scale": 1, "quote": line,
            }]);
        }
        record
    };
    json!([text(&answer.to_string())])
}
