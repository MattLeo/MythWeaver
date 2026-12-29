# MythWeaver

MythWeaver is an AI-powered Dungeon Master that runs a fully persistent D&D 5th Edition campaign entirely through conversation. You play. The AI narrates, reacts, and manages the world.

---

## What It Is

Most AI roleplaying tools are glorified chatbots — they forget what happened, invent contradictions, and have no mechanical backbone. MythWeaver is different. It combines a large language model acting as a Dungeon Master with a real game engine running underneath. The AI handles storytelling, worldbuilding, and character. The backend handles every number.

You create a character, step into a world that has never existed before, and shape it entirely through your choices. The world remembers everything.

---

## How It Works

When you send a message, it goes to the AI Dungeon Master, which has access to a suite of tools it can call against a persistent database. When you find an item, the AI doesn't just say you found it — it creates the item in the database and adds it to your inventory. When you spend gold, the gold is deducted. When you level up, your stats change. Everything that happens in the story is mechanically real.

**Combat** is fully backend-resolved. When a fight breaks out, the AI calls `start_combat` with the enemy stats it invents for the scene, initiative is rolled, and turns proceed in order. When you attack, you roll a physical d20 on screen. The backend checks it against the enemy's armor class, requests a damage roll if it hits, applies the result, then automatically resolves every enemy and ally turn — each one narrated by the AI. You never have to track hit points or do math. The AI never cheats the dice.

**The world is persistent.** Every location you visit, every NPC you meet, every piece of lore you establish gets saved to the database. The AI queries this before creating anything new, so characters and places stay consistent across sessions. Before every reply, the backend hands the AI a scene packet: where you are, who is there, what they remember, what you owe, and the facts that match what you just said. Past chapters are summarized and included, so it remembers the shape of your story across multiple play sessions.

**Actions have consequences.** A second, smaller model watches for significant actions. Kill a merchant and prices may rise at once, goods may run short in a few days, and an investigation may end with the guards at your door.

**Sessions are resumable.** When you return to the title screen, all your saved campaigns appear with your character's current state. Select one and your full chat history, inventory, abilities, and world state are restored exactly as you left them.

---

## What the AI Does

The AI's job is purely narrative and creative. It decides what the world looks like, how NPCs speak and behave, what threats emerge, and how the world reacts to your choices. It is instructed never to ask clarifying questions, never to offer you a list of options, and never to break character. It reacts to whatever you do and moves the story forward.

It has access to tools for creating and querying locations, NPCs, world facts, items, companions, and quests. It is required to use these tools rather than just narrating — if it describes you receiving a sword, that sword must exist in the database first.

---

## The Experience

You type what your character does. The AI responds with vivid literary prose — two to four paragraphs, written like a novel, never like a game menu. When the outcome is uncertain, a dice overlay appears and you roll. The result feeds back into the narrative. Combat plays out turn by turn with a short delay between each exchange, giving the fight a sense of rhythm and weight.

The world has no predetermined story. It is built entirely from your choices and the AI's improvisations in response to them. Every campaign is unique.

---

## For Developers

### Running it

1. Copy `chronicles/backend/.env.example` to `.env` in the same folder and add your Anthropic API key.
2. In `chronicles/backend`, run `cargo run`.
3. In `chronicles/frontend`, run `npm install`, then `npm run dev`, and open http://localhost:5173.

An older save is upgraded on the first start. A copy of it is kept next to it, with a name ending in `.before-upgrade-v0`.

### Testing without the API

`cargo run --bin fake-llm` starts a stand-in for the Anthropic API. Start the backend with `ANTHROPIC_BASE_URL=http://127.0.0.1:3999` and any value for the key, then type commands into the game:

| Command | What happens |
|---|---|
| `/shop` | Opens a shop |
| `/combat` | Starts a fight |
| `/roll stealth 12` | Asks for a roll |
| `/tool create_npc {"name": "Mira", ...}` | Calls any storyteller tool |
| `/action theft I pocket the locket` | Records an action and sends it to the consequence engine |
| `/say ...` | Repeats your text as the storyteller |
| `/fail` | Fails, to test the error and retry |

`cargo test` plays whole turns against the same stand-in.

### How a turn works

| Step | Code |
|---|---|
| Open a turn record, so a retry never repeats an action | `llm/turn.rs`, `db/turns.rs` |
| Gather what the storyteller needs to know | `llm/packet.rs` |
| Run the storyteller and its tools. Changes are saved together, or not at all | `llm/turn.rs`, `llm/executor.rs` |
| Decide rolls | `rules.rs` |
| Afterward: the chronicler records facts and actions | `llm/agents.rs`, `db/memory.rs` |
| Score each action and pass on the ones that matter | `db/actions.rs` |
| Decide consequences, then check and apply them | `llm/agents.rs`, `db/consequences.rs` |
| Summarize older messages into chapters | `llm/agents.rs` |

The points and limits that decide when the world reacts are at the top of `db/actions.rs` and `db/consequences.rs`.

### Changing the database

Add a numbered file to `migrations` and list it in `db/mod.rs`. Do not edit a migration that has shipped. After changing a `sqlx::query!` call, run `cargo sqlx prepare` and commit `.sqlx`, so the project builds without a database.

---

*Built by Matt Taylor · Powered by Anthropic Claude · D&D 5th Edition*