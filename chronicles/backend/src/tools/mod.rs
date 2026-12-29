use serde_json::{json, Value};
use crate::db::{quests, world::NPC_ROLES};

/// Every tool the storyteller has, in a fixed order. The list is the same in
/// every mode: a tool the prompt asks for is then never missing, and changing
/// the list between turns would throw away the prompt cache.
pub fn storyteller_tools() -> Vec<Value> {
    let mut tools = vec![request_roll_tool()];
    tools.extend(world_query_tools());
    tools.extend(world_write_tools());
    tools.extend(world_mutation_tools());
    tools.extend(quest_tools());
    tools.extend(item_tools());
    tools.push(open_shop_tool());
    tools.push(start_combat_tool());
    tools.extend(mechanical_tools());
    tools.extend(ability_tools());
    tools.extend(companion_query_tools());
    tools.extend(time_tools());
    tools.extend(progression_tools());
    tools.extend(fighter_exploration_tools());
    tools
}

/// Tools that only read, so a turn can call them without locking the save.
pub fn is_read_only(name: &str) -> bool {
    name.starts_with("query_") || name == "search_memory"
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
        tool("search_memory",
            "Search everything recorded about this campaign: people, places, promises, lore and past events. Use it when the scene packet does not cover something the player brings up.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Names and words to look for" },
                    "include_past": { "type": "boolean", "description": "Also return facts that are no longer true" }
                },
                "required": ["query"]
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
                    "notes": { "type": "string" },
                    "confirm_new": { "type": "boolean", "description": "Set to true only after a similar name was reported and this is a different place" }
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
                    "role": { "type": "string", "enum": NPC_ROLES, "description": "What they are in the world. Code uses it to decide how others react to what happens to them." },
                    "location_id": { "type": "string" },
                    "confirm_new": { "type": "boolean", "description": "Set to true only after a similar name was reported and this is a different person" }
                },
                "required": ["name", "description", "role"]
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
        tool("update_npc",
            "Update an NPC when the story changes them. A note is added to what is already known and never replaces it.",
            json!({
                "type": "object",
                "properties": {
                    "npc_id": { "type": "string" },
                    "disposition": { "type": "string", "enum": ["friendly","neutral","unfriendly","hostile","allied"] },
                    "location_id": { "type": "string" },
                    "is_alive": { "type": "boolean" },
                    "role": { "type": "string", "enum": NPC_ROLES },
                    "alias": { "type": "string", "description": "Another name this person goes by" },
                    "note": { "type": "string", "description": "One new fact about them, as a full sentence" }
                },
                "required": ["npc_id"]
            })
        ),
        tool("update_location",
            "Update a location when it changes. A note is added to what is already known and never replaces it.",
            json!({
                "type": "object",
                "properties": {
                    "location_id": { "type": "string" },
                    "description": { "type": "string" },
                    "state": { "type": "string", "description": "Its condition now, e.g. 'burned down'" },
                    "note": { "type": "string", "description": "One new fact about it, as a full sentence" }
                },
                "required": ["location_id"]
            })
        ),
        tool("move_player",
            "Move the player to a location. Must call create_location first if it does not exist.",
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

// ─── Quests ───────────────────────────────────────────────────────────────────

fn quest_tools() -> Vec<Value> {
    vec![
        tool("create_quest",
            "Record a quest the player takes on, a promise they make, or a debt they owe or are owed.",
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": quests::KINDS },
                    "title": { "type": "string" },
                    "description": { "type": "string", "description": "What has to happen, for whom, and by when" },
                    "giver_npc_id": { "type": "string" }
                },
                "required": ["kind", "title", "description"]
            })
        ),
        tool("update_quest",
            "Record progress on an open quest, promise or debt, or close it.",
            json!({
                "type": "object",
                "properties": {
                    "quest_id": { "type": "string" },
                    "status": { "type": "string", "enum": quests::STATUSES },
                    "note": { "type": "string", "description": "What happened" }
                },
                "required": ["quest_id", "status", "note"]
            })
        ),
        tool("resolve_consequence",
            "End an active consequence listed in the scene packet, once the story has settled it. For example, after the player is arrested or cleared.",
            json!({
                "type": "object",
                "properties": {
                    "consequence_id": { "type": "string" },
                    "outcome": { "type": "string" }
                },
                "required": ["consequence_id", "outcome"]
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
                    "item_id": { "type": "string" },
                    "how": { "type": "string", "enum": ["found","bought","gifted","reward","stolen"] },
                    "from_npc_id": { "type": "string", "description": "Who it came from, if anyone" }
                },
                "required": ["item_id", "how"]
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
            "Take a short or long rest. Restores what that rest restores and moves the clock by itself: 3 hours for a short rest, 24 for a long one.",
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
            "Move the clock forward for travel, work or waiting. One step is 3 hours. Do not use it for rests: the rest tool moves the clock itself.",
            json!({
                "type": "object",
                "properties": {
                    "steps": { "type": "integer" },
                    "reason": { "type": "string" }
                },
                "required": ["steps", "reason"]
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
                "started_by": { "type": "string", "enum": ["player","enemy"], "description": "Who attacked first" },
                "enemies": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "enemy_name": { "type": "string" },
                            "npc_id": { "type": "string", "description": "Their id if they are an existing NPC. If they fall, code records the death." },
                            "enemy_description": { "type": "string" },
                            "enemy_type": { 
                                "type": "string", 
                                "enum": ["humanoid_basic", "humanoid_ranged", "humanoid_magic", "beast"] ,
                                "description":  "Determines combat behavior. humanoid_basic/beast = melee only. humanoid_ranged = ranged attacks. humanoid_magic = casts spells from spell_list."
                            },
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
                            "npc_id": { "type": "string", "description": "Their id if they are an existing NPC" },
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
            "required": ["enemies", "started_by"]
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
        "Request a dice roll from the player for a skill check, saving throw or ability check. You set the difficulty. Code adds the character's modifier, decides success or failure, and returns the verdict. Request one roll at a time.",
        json!({
            "type": "object",
            "properties": {
                "die": { "type": "string", "enum": ["d4","d6","d8","d10","d12","d20","d100"] },
                "skill": { "type": "string", "description": "e.g. 'Perception', 'Stealth', 'Constitution saving throw'" },
                "dc": { "type": "integer", "description": "Difficulty class" },
                "reason": { "type": "string", "description": "Brief narrative reason for the roll" },
                "lead_in": { "type": "string", "description": "One to three sentences of prose shown to the player before the roll, up to the moment of the attempt" }
            },
            "required": ["die", "skill", "dc", "reason", "lead_in"]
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