use serde_json::{json, Value};
use crate::models::GameState;

pub fn tools_for_state(state: &GameState) -> Vec<Value> {
    match state {
        GameState::Exploration => exploration_tools(),
        GameState::Combat      => combat_tools(),
        GameState::Dialogue    => exploration_tools(),
        GameState::Rest        => rest_tools(),
        GameState::Leveling    => leveling_tools(),
        GameState::Shopping    => shopping_tools(),
    }
}

fn exploration_tools() -> Vec<Value> {
    let mut tools = vec![];
    tools.extend(world_query_tools());
    tools.extend(world_write_tools());
    tools.extend(world_mutation_tools());
    let items=item_tools();
    if let Some(create)=items.iter().find(|t|t["function"]["name"]=="create_item"){
        let mut grant=create.clone();grant["function"]["name"]=json!("grant_item");grant["function"]["description"]=json!("Atomically create and transfer a newly acquired item to the player. Use for confirmed acquisitions instead of separate create/give calls.");tools.push(grant);
    }
    tools.extend(items);
    tools.extend(companion_query_tools());
    tools.extend(time_tools());
    tools.extend(session_tools());
    tools.extend(progression_tools());
    tools.extend(fighter_exploration_tools());
    tools.extend(mechanical_tools());
    tools.extend(ability_tools());
    tools.push(open_shop_tool());
    tools.push(start_combat_tool());
    tools
}

fn combat_tools() -> Vec<Value> {
    // Combat is now fully UI-driven. The model only initiates combat
    // and awards XP after victory. Everything else is handled by the
    // combat UI making direct API calls to the backend.
    let mut tools = vec![];
    tools.extend(world_query_tools());
    tools
}

fn rest_tools() -> Vec<Value> {
    let mut tools = vec![];
    tools.extend(ability_tools());
    tools.extend(time_tools());
    tools.extend(session_tools());
    tools
}

fn leveling_tools() -> Vec<Value> {
    vec![]
}

fn shopping_tools() -> Vec<Value> { world_query_tools() }

pub fn narrative_tools() -> Vec<Value>{
    vec![
        tool("update_thread","Create or update a named quest or unresolved narrative thread.",json!({"type":"object","properties":{"title":{"type":"string"},"description":{"type":"string"},"status":{"type":"string","enum":["open","resolved","failed"]},"deadline_day":{"type":"integer"},"deadline_minute":{"type":"integer","description":"Minute of day 0–1439, default midnight; omit deadline fields to keep existing deadline"}},"required":["title","description","status"]})),
        tool("schedule_development","Schedule a plausible future off-screen world development for a campaign day. The future event is a plan, not yet canon.",json!({"type":"object","properties":{"due_day":{"type":"integer"},"minute_of_day":{"type":"integer","description":"0–1439, defaults to midnight"} ,"description":{"type":"string"}},"required":["due_day","description"]})),
        tool("surface_development","Mark a due development from context as surfaced after incorporating it into the scene. Use the exact ID.",json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]})),
        tool("define_world_actor","Register an established NPC or faction with an autonomous goal. Its outcome becomes canon after duration days if sufficient resources remain. Never prescribe player actions or irreversible player effects.",json!({"type":"object","properties":{"kind":{"type":"string","enum":["npc","faction"]},"name":{"type":"string"},"npc_id":{"type":"string"},"goal":{"type":"string"},"outcome":{"type":"string"},"duration_days":{"type":"integer"},"resources":{"type":"integer"},"daily_cost":{"type":"integer"}},"required":["kind","name","goal","outcome","duration_days","resources","daily_cost"]})),
        tool("revise_world_goal","Revise a known actor's goal after an actual world change or player intervention. Resets progress; pause if the goal is blocked.",json!({"type":"object","properties":{"actor_id":{"type":"string"},"goal":{"type":"string"},"outcome":{"type":"string"},"duration_days":{"type":"integer"},"resources":{"type":"integer"},"daily_cost":{"type":"integer"},"status":{"type":"string","enum":["active","paused"]}},"required":["actor_id","goal","outcome","duration_days","resources","daily_cost","status"]})),
        tool("set_faction_relation","Set a relationship between two simulated factions. Negative means allied, positive means hostile, zero neutral.",json!({"type":"object","properties":{"actor_a":{"type":"string"},"actor_b":{"type":"string"},"tension":{"type":"integer"}},"required":["actor_a","actor_b","tension"]})),
        tool("cancel_development","Cancel a future scheduled development if changed world circumstances invalidate it.",json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]})),
        tool("apply_check_effect","Persist an established, mechanically justified temporary effect on future checks. Not for speculative bonuses. target is all, an exact skill, ability abbreviation, or saving_throw; expires_day is inclusive; remaining_uses is optional.",json!({"type":"object","properties":{"label":{"type":"string"},"target":{"type":"string"},"kind":{"type":"string","enum":["advantage","disadvantage","flat","bonus_d4","penalty_d4"]},"value":{"type":"integer"},"expires_day":{"type":"integer"},"remaining_uses":{"type":"integer"}},"required":["label","target","kind"]})),
    ]
}

// ─── World Query ──────────────────────────────────────────────────────────────

fn world_query_tools() -> Vec<Value> {
    vec![
        tool("query_location",
            "Get a location by name or ID. Returns description, state, connections, and NPCs present.",
            json!({
                "type": "object",
                "properties": {
                    "identifier": { "type": "string", "description": "Location name or ID" }
                },
                "required": ["identifier"]
            })
        ),
        tool("query_npc",
            "Get an NPC by name or ID.",
            json!({
                "type": "object",
                "properties": {
                    "identifier": { "type": "string" }
                },
                "required": ["identifier"]
            })
        ),
        tool("query_world_facts",
            "Search canonized world lore by keyword.",
            json!({
                "type": "object",
                "properties": {
                    "keyword": { "type": "string" }
                },
                "required": ["keyword"]
            })
        ),
        /* -- Already being handled by query location 
        tool("query_nearby_npcs",
            "Get all NPCs at a given location.",
            json!({
                "type": "object",
                "properties": {
                    "location_id": { "type": "string" }
                },
                "required": ["location_id"]
            })
        ),
        */
        /* -- Should already be returned via the query_location
        tool("query_connected_locations",
            "Get all locations connected to a given location.",
            json!({
                "type": "object",
                "properties": {
                    "location_id": { "type": "string" }
                },
                "required": ["location_id"]
            })
        ),
        */
        tool("query_player_state",
            "Get full current player state: HP, AC, XP, level, subclass, currency, location, inventory, abilities, weapon masteries, maneuvers, and superiority dice.",
            json!({ "type": "object", "properties": {} })
        ),
        /*  -- TIme of day is being passed via the prompt, removing for now
        tool("query_time",
            "Get the current time of day, day number, and season.",
            json!({ "type": "object", "properties": {} })
        ),
        */
    ]
}

// ─── World Write ──────────────────────────────────────────────────────────────

fn world_write_tools() -> Vec<Value> {
    vec![
        tool("create_location",
            "Create and persist a new location in the world.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "location_type": { "type": "string", "enum": ["city","town","village","dungeon","wilderness","building","room","area"] },
                    "description": { "type": "string" },
                    "connected_to": { "type": "string", "description": "ID of location to connect to" },
                    "travel_notes": { "type": "string" },
                    "distance_meters": { "type": "integer", "description":"Measured route distance (1–160000 meters)" },
                    "terrain": {"type":"string","enum":["normal","difficult"]},
                    "notes": { "type": "string" }
                },
                "required": ["name", "location_type", "description"]
            })
        ),
        tool("create_npc",
            "Create and persist a new NPC. ALWAYS call this before introducing any named NPC in the narrative.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "race": { "type": "string" },
                    "occupation": { "type": "string" },
                    "description": { "type": "string" },
                    "personality": { "type": "string" },
                    "disposition": { "type": "string", "enum": ["friendly","neutral","unfriendly","hostile","allied"] },
                    "location_id": { "type": "string" }
                },
                "required": ["name", "description"]
            })
        ),
        tool("add_world_fact",
            "Canonize a piece of world lore, history, faction info, or quest detail.",
            json!({
                "type": "object",
                "properties": {
                    "category": { "type": "string" },
                    "title": { "type": "string" },
                    "content": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title", "content"]
            })
        ),
    ]
}

// ─── World Mutation ───────────────────────────────────────────────────────────

fn world_mutation_tools() -> Vec<Value> {
    vec![
        tool("set_npc_schedule","Replace an existing NPC daily routine with nonoverlapping clock intervals. Empty slots clears the routine. Use activity shop for merchant operating hours. Times are minute of day; midnight spanning allowed.",json!({"type":"object","properties":{"npc_id":{"type":"string"},"slots":{"type":"array","items":{"type":"object","properties":{"location_id":{"type":"string"},"start_minute":{"type":"integer"},"end_minute":{"type":"integer"},"activity":{"type":"string"}},"required":["location_id","start_minute","end_minute","activity"]}}},"required":["npc_id","slots"]})),
        tool("query_npc_schedule","Read a known NPC daily routine.",json!({"type":"object","properties":{"npc_id":{"type":"string"}},"required":["npc_id"]})),
        tool("update_npc",
            "Update an NPC's disposition, location, alive status, or notes.",
            json!({
                "type": "object",
                "properties": {
                    "npc_id": { "type": "string" },
                    "disposition": { "type": "string", "enum": ["friendly","neutral","unfriendly","hostile","allied"] },
                    "location_id": { "type": "string" },
                    "is_alive": { "type": "boolean" },
                    "notes": { "type": "string" }
                },
                "required": ["npc_id"]
            })
        ),
        tool("update_location",
            "Update a location's description, state, or notes.",
            json!({
                "type": "object",
                "properties": {
                    "location_id": { "type": "string" },
                    "description": { "type": "string" },
                    "state": { "type": "string" },
                    "notes": { "type": "string" }
                },
                "required": ["location_id"]
            })
        ),
        tool("set_travel_route","Establish or update a known direct route distance and terrain between two existing locations. Use plausible distance supported by the world. Walking speed is 4800 m/hour, difficult terrain halves speed.",json!({"type":"object","properties":{"from_location":{"type":"string"},"to_location":{"type":"string"},"distance_meters":{"type":"integer"},"terrain":{"type":"string","enum":["normal","difficult"]}},"required":["from_location","to_location","distance_meters","terrain"]})),
        tool("move_player",
            "Move the player to a location; time is charged automatically using the route. Initial placement and staying at the same location cost no time. Do not separately advance time for travel.",
            json!({
                "type": "object",
                "properties": {
                    "location_id": { "type": "string" }
                },
                "required": ["location_id"]
            })
        ),
        tool("update_currency",
            "Update player currency. Pass the amount of each denomination to add (positive) or subtract (negative). Never do math yourself — just pass the denominations as stated. The backend handles all conversion and rollup automatically.",
            json!({
                "type": "object",
                "properties": {
                    "platinum": { "type": "integer", "description": "Platinum pieces to add or subtract" },
                    "gold":     { "type": "integer", "description": "Gold pieces to add or subtract" },
                    "silver":   { "type": "integer", "description": "Silver pieces to add or subtract" },
                    "copper":   { "type": "integer", "description": "Copper pieces to add or subtract" },
                    "reason":   { "type": "string",  "description": "Why currency is changing" }
                },
                "required": ["reason"]
            })
        ),
    ]
}

// ─── Items ────────────────────────────────────────────────────────────────────

fn item_tools() -> Vec<Value> {
    vec![
        tool("create_item",
            "Create a new item. Specify weapon_type for weapons so mastery can apply.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "item_type": { "type": "string", "enum": ["weapon","armor","shield","consumable","wondrous","quest"] },
                    "damage_die": { "type": "string" },
                    "damage_type": { "type": "string" },
                    "weapon_range": { "type": "string", "enum": ["melee","ranged"] },
                    "weapon_type": { "type": "string", "description": "Specific weapon name e.g. 'longsword', 'greataxe'" },
                    "base_ac": { "type": "integer" },
                    "armor_type": { "type": "string", "enum": ["light","medium","heavy"] },
                    "rarity": { "type": "string", "enum": ["common","uncommon","rare","very_rare","legendary"] },
                    "notes": { "type": "string" }
                },
                "required": ["name", "description", "item_type"]
            })
        ),
        tool("give_item",
            "Transfer an item to the player's inventory.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" }
                },
                "required": ["item_id"]
            })
        ),
        tool("remove_item",
            "Remove an item from the player's inventory.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "quantity": { "type": "integer", "default": 1 }
                },
                "required": ["item_id"]
            })
        ),
        tool("equip_item",
            "Move an item to an equipment slot.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "slot": { "type": "string", "enum": ["main_hand","off_hand","armor","shield","cloak","ring_1","ring_2","boots","helmet","amulet"] }
                },
                "required": ["item_id", "slot"]
            })
        ),
        tool("unequip_item",
            "Move an equipped item back to inventory.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" }
                },
                "required": ["item_id"]
            })
        ),
        tool("use_item",
            "Consume a consumable item and apply its mechanical effect.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" }
                },
                "required": ["item_id"]
            })
        ),
        tool("query_items",
            "Get the player's full inventory and equipped items.",
            json!({ "type": "object", "properties": {} })
        ),
    ]
}

// ─── Shopping ─────────────────────────────────────────────────────────────────

fn open_shop_tool() -> Value {
    tool("open_shop",
        "Open a shop interface for the player. Call this when the player wants to browse and buy items from a merchant. Populate with items appropriate to the shop type and location. Prices must follow D&D 5e PHB values — common goods cost copper or silver, weapons and armor cost gold. NEVER open a shop without items.",
        json!({
            "type": "object",
            "properties": {
                "shop_name": { "type": "string", "description": "Name of the shop e.g. 'Thornwall Armory', 'The Wandering Cauldron'" },
                "shop_type": {
                    "type": "string",
                    "enum": ["general", "blacksmith", "alchemist", "magic", "fletcher", "tailor", "jeweler", "inn", "black_market"]
                },
                "merchant_npc_id": { "type": "string", "description": "ID of the merchant NPC if one exists" },
                "items": {
                    "type": "array",
                    "description": "Items available for purchase. Include 6-15 items appropriate to the shop type.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "description": { "type": "string" },
                            "item_type": { "type": "string", "enum": ["weapon", "armor", "shield", "consumable", "wondrous", "quest"] },
                            "price_pp": { "type": "integer", "default": 0 },
                            "price_gp": { "type": "integer", "default": 0 },
                            "price_sp": { "type": "integer", "default": 0 },
                            "price_cp": { "type": "integer", "default": 0 },
                            "quantity": { "type": "integer", "default": 1 },
                            "damage_die": { "type": "string" },
                            "damage_type": { "type": "string" },
                            "weapon_range": { "type": "string", "enum": ["melee", "ranged"] },
                            "weapon_type": { "type": "string" },
                            "base_ac": { "type": "integer" },
                            "armor_type": { "type": "string", "enum": ["light", "medium", "heavy", "shield"] },
                            "rarity": { "type": "string", "enum": ["common", "uncommon", "rare", "very_rare", "legendary"] },
                            "notes": { "type": "string" }
                        },
                        "required": ["name", "description", "item_type", "quantity"]
                    }
                }
            },
            "required": ["shop_name", "shop_type", "items"]
        })
    )
}

// ─── Mechanical ───────────────────────────────────────────────────────────────
// apply_damage removed — all damage is resolved by the combat UI directly.
// apply_healing kept for narrative healing outside combat (potions, NPC healers, etc.)

fn mechanical_tools() -> Vec<Value> {
    vec![
        request_roll_tool(),
        tool("apply_healing",
            "Heal the player from a non-combat source — potion, NPC healing, environmental effect. Cannot exceed max HP.",
            json!({
                "type": "object",
                "properties": {
                    "amount": { "type": "integer" },
                    "source": { "type": "string" }
                },
                "required": ["amount"]
            })
        ),
    ]
}

// ─── Companions ───────────────────────────────────────────────────────────────

fn companion_query_tools() -> Vec<Value> {
    vec![
        tool("query_companions",
            "Get all active companions.",
            json!({ "type": "object", "properties": {} })
        ),
        tool("create_companion",
            "Create a new companion.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "companion_type": { "type": "string", "enum": ["ally","familiar","animal","hireling","summon"] },
                    "description": { "type": "string" },
                    "personality": { "type": "string" },
                    "disposition": { "type": "string", "enum": ["friendly","neutral","allied"] },
                    "current_hp": { "type": "integer" },
                    "max_hp": { "type": "integer" },
                    "armor_class": { "type": "integer" },
                    "attack_bonus": { "type": "integer" },
                    "damage_die": { "type": "string", "enum": ["d4","d6","d8","d10","d12"] },
                    "damage_bonus": { "type": "integer" },
                    "damage_type": { "type": "string" },
                    "notes": { "type": "string" }
                },
                "required": ["name", "companion_type", "description"]
            })
        ),
        tool("update_companion",
            "Update a companion's disposition, location, active status, or notes.",
            json!({
                "type": "object",
                "properties": {
                    "companion_id": { "type": "string" },
                    "disposition": { "type": "string" },
                    "location_id": { "type": "string" },
                    "is_active": { "type": "boolean" },
                    "notes": { "type": "string" }
                },
                "required": ["companion_id"]
            })
        ),
        tool("move_companion",
            "Move a companion to a different location.",
            json!({
                "type": "object",
                "properties": {
                    "companion_id": { "type": "string" },
                    "location_id": { "type": "string" }
                },
                "required": ["companion_id", "location_id"]
            })
        ),
    ]
}

// ─── Progression ──────────────────────────────────────────────────────────────

fn progression_tools() -> Vec<Value> {
    vec![
        tool("award_experience",
            "Award XP to the player after meaningful combat or roleplay milestones.",
            json!({
                "type": "object",
                "properties": {
                    "amount": { "type": "integer" },
                    "reason": { "type": "string" }
                },
                "required": ["amount", "reason"]
            })
        ),
    ]
}

// ─── Abilities ────────────────────────────────────────────────────────────────

fn ability_tools() -> Vec<Value> {
    vec![
        tool("query_abilities",
            "Get all current ability pools for the player.",
            json!({ "type": "object", "properties": {} })
        ),
        tool("use_ability",
            "Spend one or more uses of a player ability.",
            json!({
                "type": "object",
                "properties": {
                    "ability_id": { "type": "string" },
                    "uses": { "type": "integer", "default": 1 }
                },
                "required": ["ability_id"]
            })
        ),
        tool("rest",
            "Take a short or long rest. Long rest restores all HP, resets death saves, and refreshes all abilities.",
            json!({
                "type": "object",
                "properties": {
                    "rest_type": { "type": "string", "enum": ["short","long"] }
                },
                "required": ["rest_type"]
            })
        ),
    ]
}

// ─── Time ─────────────────────────────────────────────────────────────────────

fn time_tools() -> Vec<Value> {
    vec![
        tool("advance_time",
            "Advance game time for explicit waiting or extended activities, not travel, rest, combat or shopping (those are timed automatically). Ordinary dialogue and investigation have default engine durations. Provide minutes and activity.",
            json!({
                "type": "object",
                "properties": {
                    "minutes": { "type": "integer", "description":"Positive elapsed minutes; waiting max 1440; investigation max 120; dialogue/interaction max 60; other max 240" },
                    "activity": {"type":"string","enum":["waiting","investigation","dialogue","interaction","other"]},
                    "steps": {"type":"integer","description":"Deprecated legacy checkpoint format only; do not use for new calls"},
                    "reason": { "type": "string" }
                },
                "required": ["reason"]
            })
        ),
    ]
}

// ─── Events ───────────────────────────────────────────────────────────────────

fn event_tools() -> Vec<Value> {
    vec![
        tool("create_event_table",
            "Create a named event table for random encounters or world events.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "location_type": { "type": "string" },
                    "trigger_type": { "type": "string", "enum": ["travel","rest","time","location_enter","manual"] },
                    "trigger_chance": { "type": "integer", "default": 30 }
                },
                "required": ["name", "trigger_type"]
            })
        ),
        tool("add_event_entry",
            "Add an event to an event table.",
            json!({
                "type": "object",
                "properties": {
                    "table_id": { "type": "string" },
                    "event_type": { "type": "string", "enum": ["encounter","environmental","world","discovery","personal"] },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "weight": { "type": "integer", "default": 10 },
                    "is_repeatable": { "type": "boolean", "default": true }
                },
                "required": ["table_id", "event_type", "title", "description"]
            })
        ),
        tool("query_event_tables",
            "List all event tables for this campaign.",
            json!({ "type": "object", "properties": {} })
        ),
        tool("trigger_event",
            "Manually trigger a specific event entry.",
            json!({
                "type": "object",
                "properties": {
                    "event_entry_id": { "type": "string" }
                },
                "required": ["event_entry_id"]
            })
        ),
    ]
}

// ─── Session ──────────────────────────────────────────────────────────────────

fn session_tools() -> Vec<Value> {
    vec![
        tool("get_session_summaries",
            "Get summaries of past sessions for continuity.",
            json!({ "type": "object", "properties": {} })
        ),
        tool("add_session_note",
            "Save an important note about this session.",
            json!({
                "type": "object",
                "properties": {
                    "note": { "type": "string" }
                },
                "required": ["note"]
            })
        ),
    ]
}

// ─── Combat ───────────────────────────────────────────────────────────────────

fn start_combat_tool() -> Value {
    tool("start_combat",
        "Initiate a combat encounter. Call this the instant any hostile encounter begins, before writing any narrative. Include ALL enemies and any NPC allies who would logically join the fight. Registered companions are added automatically.",
        json!({
            "type": "object",
            "properties": {
                "combat_mode":{"type":"string","enum":["tactical","abstract"],"description":"Tactical is default; abstract only when player requests quick combat."},
                "battlefield":{"type":"object","properties":{"width":{"type":"integer"},"height":{"type":"integer"},"tiles":{"type":"array","items":{"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"},"kind":{"type":"string","enum":["wall","difficult","cover"]}},"required":["x","y","kind"]}}},"required":["width","height"]},
                "enemies": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "enemy_name": { "type": "string" },
                            "enemy_description": { "type": "string" },
                            "enemy_type": { 
                                "type": "string", 
                                "enum": ["humanoid_basic", "humanoid_ranged", "humanoid_magic", "beast"] ,
                                "desciription":  "Determines combat behavior. humanoid_basic/beast = melee only. humanoid_ranged = ranged attacks. humanoid_magic = casts spells from spell_list."
                            },
                            "speed_feet":{"type":"integer"},"reach_feet":{"type":"integer"},"size":{"type":"integer","description":"Footprint side length in tiles: 1 or 2"},
                            "enemy_hp": { "type": "integer" },
                            "enemy_ac": { "type": "integer" },
                            "enemy_damage_die": { "type": "string", "enum": ["d4","d6","d8","d10","d12"] },
                            "enemy_damage_bonus": { "type": "integer" },
                            "enemy_damage_type": { "type": "string" },
                            "enemy_attack_bonus": { "type": "integer" },
                            "enemy_weapon_name": { "type": "string", "description": "Name of the weapon or natural attack e.g. 'rusty shortsword', 'claws', 'bone club'" },
                            "spell_list": {
                                "type": "array",
                                "description": "Required for humanoid_magic type. Choose 2-4 spells from the available spell list.",
                                "items": { 
                                    "type": "string",
                                    "enum": [
                                        "fire_bolt", "ray_of_frost", "poison_spray", "magic_missile", 
                                        "burning_hands", "chill_touch", "thunderwave"
                                    ]
                                }
                            }
                        },
                        "required": ["enemy_name","enemy_hp","enemy_ac","enemy_damage_die","enemy_damage_type", "enemy_type"]
                    }
                },
                "allies": {
                    "type": "array",
                    "description": "NPC allies who join the fight — town guards, bystanders, hired help etc. Do not include registered companions here.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "description": { "type": "string" },
                            "hp": { "type": "integer" },
                            "ac": { "type": "integer" },
                            "attack_bonus": { "type": "integer" },
                            "damage_die": { "type": "string", "enum": ["d4","d6","d8","d10","d12"] },
                            "damage_bonus": { "type": "integer" },
                            "damage_type": { "type": "string" },
                            "weapon_name": { "type": "string" }
                        },
                        "required": ["name","hp","ac","damage_die","damage_type"]
                    }
                }
            },
            "required": ["enemies"]
        })
    )
}

// ─── Fighter Exploration ──────────────────────────────────────────────────────

fn fighter_exploration_tools() -> Vec<Value> {
    vec![
        tool("change_weapon_mastery",
            "Fighter: Swap one weapon mastery choice after a long rest.",
            json!({
                "type": "object",
                "properties": {
                    "old_weapon": { "type": "string" },
                    "new_weapon": { "type": "string" },
                    "new_property": {
                        "type": "string",
                        "enum": ["cleave","graze","nick","push","sap","slow","topple","vex"]
                    }
                },
                "required": ["old_weapon", "new_weapon", "new_property"]
            })
        ),
        tool("query_weapon_masteries",
            "Get the player's current weapon mastery selections.",
            json!({ "type": "object", "properties": {} })
        ),
    ]
}

// ─── Shared ───────────────────────────────────────────────────────────────────

pub fn request_roll_tool() -> Value {
    tool("request_roll",
        "Request a dice roll from the player for skill checks, saving throws, and ability checks.",
        json!({
            "type": "object",
            "properties": {
                "die": { "type": "string", "enum": ["d20"] },
                "skill": { "type": "string", "description": "e.g. 'Perception', 'Stealth', 'Constitution saving throw'" },
                "dc": { "type": "integer", "description": "Difficulty class" },
                "reason": { "type": "string", "description": "Brief narrative reason for the roll" },
                "mode": { "type": "string", "enum": ["normal","advantage","disadvantage"], "description":"Situational effect only; engine applies persisted effects." }
            },
            "required": ["die", "skill", "dc", "reason"]
        })
    )
}

fn tool(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters
        }
    })
}