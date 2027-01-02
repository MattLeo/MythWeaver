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

**The world is persistent.** Every location you visit, every NPC you meet, every piece of lore you establish gets saved to the database. The AI queries this before creating anything new, so characters and places stay consistent across sessions. Past sessions are summarized and fed back into the AI's context so it remembers the shape of your story even across multiple play sessions.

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

*Built by Matt Taylor · Powered by Anthropic Claude · D&D 5th Edition*

## GPT v1 AI architecture

This branch uses durable AI turns and an authoritative Rust check resolver. The
DM model proposes actions through tools; it narrates only after receiving their
results. A roll is persisted, animated in the UI, and resumed using its tool
call ID. Model requests and tool outcomes are checkpointed. New tool mutations, receipts and checkpoints commit atomically. Older interrupted mutations from prior builds remain fail-closed.

### Configuration

Set `LLM_MODEL` explicitly to a tool-capable model available from the selected
provider. Set `LLM_PROVIDER` to one of these:

| Provider | API key environment variable |
| --- | --- |
| anthropic (default) | ANTHROPIC_API_KEY |
| openai | OPENAI_API_KEY |
| openrouter | OPENROUTER_API_KEY |
| gemini | GEMINI_API_KEY |
| ollama / compatible | LLM_API_KEY (optional for local endpoints) |

For compatible providers, `LLM_ENDPOINT` can override the full chat-completions
URL. `LLM_MAX_TOKENS` defaults to 2048. Set `LLM_ARCHIVIST_MODEL` optionally to
a smaller model **at the same provider** for the tool-free journal and session
summarization tasks. Set `LLM_NARRATOR_MODEL` at the same provider to enable an optional, tool-free prose refinement pass (off by default). Anthropic static instructions use ephemeral cache
directives; cache hits depend on the model and provider minimum prefix size.

Example local configuration (choose an installed tool-capable model):

```dotenv
LLM_PROVIDER=ollama
LLM_ENDPOINT=http://127.0.0.1:11434/v1/chat/completions
LLM_MODEL=your-installed-model
```

The additive migration 005 creates durable turns, FTS5-indexed campaign events,
narrative threads and scheduled developments. Existing campaign tables remain.
The context builder retrieves the immediate scene, relevant world facts,
historical events, active threads and due developments, alongside a bounded
conversation window and journal. Scheduled developments are proposed future
events that the DM can surface once the appropriate game day arrives.

### Extended architecture

The typed Director is read-only and defaults to the primary model. Set
`LLM_DIRECTOR_MODEL` to a model from the same provider, or
`LLM_PLANNER_ENABLED=false` to use only the direct tool loop. The planner
proposes an intent/action and a typed check when necessary. The engine resolves
the check before DM narration, persists its outcome, and prevents duplicate
checks in the same turn. Invalid planner output falls back to the direct loop.

Optional semantic memory uses an OpenAI-compatible embeddings endpoint:

```dotenv
LLM_EMBEDDING_ENDPOINT=http://127.0.0.1:11434/v1/embeddings
LLM_EMBEDDING_MODEL=your-installed-embedding-model
# LLM_EMBEDDING_API_KEY=optional-key
```

Embedding requests send campaign event excerpts to the endpoint you configure.
Without configuration (or on service errors), FTS5 retrieval still works.
Vectors are stored per event and endpoint/model; up to 32 unindexed campaign
events are processed asynchronously after each completed turn. Retrieval ranks
up to 5,000 indexed events using cosine similarity.

The world simulator progresses living NPC and faction objectives once per
campaign day. Objectives spend resources, pause when blocked, and emit canon
events on completion. Faction tension changes when goals complete. Future
developments occur on their due days independently of the narration; the DM can
cancel or revise them before they occur. These are narrative-world facts, not
automatic changes to player inventory or character decisions.

All DM database actions now share a single SQLite transaction with their
event receipt and checkpoint. The existing pool-based database entrypoints
delegate to connection-based implementations. A failed action, including a
partially populated shop, rolls back rather than leaving partial changes.
Use grant_item for atomic item creation and acquisition. Earlier individually
committed actions remain canon when a turn is discarded; transactions do not
remain open over model requests or player input. Old "executing" checkpoints
from earlier builds still require inspection and explicit discard.

Skill checks resolve situational advantage/disadvantage (cancelling each other),
equipment and active saving throw effects, persistent bounded check effects,
Bless/Bane, Bard Jack of All Trades, Rogue Reliable Talent, and applicable
Cleric/Druid order bonuses. The roll overlay exposes actual dice and modifiers.
Effect consumption and the stored result are committed together.

### Testing and limitations

- Back up your campaign database before installing this experimental branch.
  Migrations 005 and 006 are additive.
- This is a procedural world simulation, not a full off-screen combat or
  economic engine. Actor outcomes become canon world facts; changing NPC
  stats or geography still requires appropriate explicit game tools.
- The planner does not replace the DM's reasoning or tool validation; only its
  typed check is mechanically executed before the normal tool loop.
- The transaction boundary is an individual DM action. Existing separate
  player-facing API operations are not one global campaign transaction.
- The check rules cover the listed features, not every D&D condition,
  optional rule, or spell. Live provider and gameplay testing are still needed.

Run `cargo test` from `chronicles/backend` with `DATABASE_URL` pointing to a
SQLite database initialized with migrations 001, 005, 006, 007 and 008 (SQLx checks
existing query macros at compile time). CI creates this database automatically.
Run `npm ci && npm run build` from `chronicles/frontend`.

### Opus-inspired storyteller framework (GPT v1)

Compared against `opus_v1` at `ea2ebd4`: this branch adopts its code-built scene
packet, durable chronicler and bounded consequences while retaining the
provider-independent director, authoritative checks, transactional tool receipts,
semantic recall and faction simulator.

- The scene packet supplies inventory, companions, partial-name recall of
  off-scene entities, evidence-linked historical observations, recent chapters
  and current local consequences. Existing lexical/semantic event retrieval and
  structured world context remain available.
- Each completed turn atomically creates a chronicler job. A single persistent
  worker extracts observations with exact narrative quotes and campaign-scoped
  subject IDs, proposes at most three consequences and creates a chapter every
  ten completed turns. Interrupted jobs recover on startup; failures retry with
  backoff up to five attempts and remain inspectable in `chronicle_jobs`.
  Background outputs are hypotheses/history, not authority over player state.
- Consequences activate on game-clock steps, progress investigations and expire;
  local prices and stock are adjusted when a new shop is seeded, and eligible
  NPC dispositions change at activation. Existing shop inventories are not
  repriced. Limits are enforced in code; witness/economic quote checks are
  heuristic, not semantic proof. Consequences never directly change player
  currency, HP or inventory. The background worker is eventually consistent:
  delayed jobs take effect at the next clock tick. No new player-facing job UI.
- Migration 007 is additive and version-tracked; saves on disk with campaigns
  receive a consistent pre-upgrade SQLite backup before 007. It does not convert
  Opus-only save databases. Keep a separate backup of your actual campaign.
- `LLM_PROVIDER=fake` starts the backend without model credentials or network
  inference. It produces deterministic fixture narration and empty chronicler
  output for smoke tests; it is not a gameplay model.
- Unlike the Opus whole-turn transaction, GPT retains per-action atomic commits
  with durable resumable checkpoints. No database transaction spans a model
  request or player dice animation. Explicitly abandoning an unfinished turn
  does not undo earlier committed actions.

### Precise campaign clock (migration 008)

The authoritative elapsed time is seconds since Day 1 00:00, starting at
08:00. Day, period and season are persisted projections; the sidebar shows
HH:MM. The game is paused between actions and while offline. Existing saves
are backed up and their old time labels mapped to representative same-day
times; existing consequence/job timestamps are converted as well. A season
lasts 90 complete days (a 360-day cycle).

- Normal completed dialogue, investigation and interaction cost 2, 10 and
  5 minutes respectively; other unclassified exploration costs one minute.
  These are defaults, applied only when the turn has no successful explicit
  time-consuming tool; combat/shop aftermath messages are excluded.
  The default cost commits with the final response; developments triggered
  by that cost are available in the resulting state and next scene packet.
- Explicit waits and extended activity use bounded minute estimates. Old
  queued step requests are supported at three hours per legacy step. The
  engine rejects repeated explicit advances within a turn.
- A short rest costs one hour, a long rest eight hours. Rest resource
  changes and elapsed time commit together. A completed shopping visit costs
  ten minutes at close. Each completed combat round costs six seconds, with
  clock and round advancement in one transaction; unfinished rounds are not
  charged. The combat system's other API mutations retain their old boundaries.
- Travel uses persisted direct-route distances and terrain (4,800 meters/hour
  normal, half speed on difficult terrain, rounded up to a whole minute).
  Unknown routes use a 400-meter local default; set a longer route explicitly
  before travel. First placement and moving to the current location cost zero.
  Routes do not yet model multi-leg pathfinding, travel fatigue or overnight
  breaks. The model still establishes fictional distances; the engine computes
  duration.
- The scheduler processes due off-screen developments at precise timestamps
  (day + minute-of-day), daily autonomous goals, consequence activation and
  expiration, and optional quest deadlines. A deadline is authoritative when
  attached to an open quest; it fails when the clock reaches it. Large jumps
  process due events on the next scheduler tick; there is no full per-second
  simulation. Pending temporary check effects still use campaign-day expiry.
- NPC daily routines, shop opening hours, weather and encounter interruptions
  are future features enabled by the clock, not implemented by this migration.

### GPT v2: spatial combat and NPC routines (migration 009)

New encounters default to tactical combat, with optional DM tool combat_mode
abstract for explicit quick combat. Older saves with encounters lacking a map
retain abstract combat. Tactical encounter rows contain a validated, persisted
6–30 by 6–30 grid (default 12×10), optional wall, difficult and cover tiles,
and tokens with footprints of one or two tiles. An automatic deployment places
the player/allies on the left and enemies on the right. Grid tiles are five feet;
diagonals cost five feet but cannot cut occupied corners. The server computes
legal paths, movement budget and basic range/line of sight. Difficult tiles cost
double; ranged player attacks into cover receive +2 AC and extended weapon range
uses a second die. Dash uses an otherwise unused action. Player base speed is 30
feet; enemy speed, reach/range and size are validated model proposals. Ranged
enemy attacks default to 60 feet. Auto actors search a complete weighted route around obstacles toward legal attack
positions, stop at their turn's movement limit, and skip attacks they cannot reach. Current threat/target priority, HP, original
attack formulas, initiative and six-second round timing remain in use.
The existing modal shows the map, valid movement cells, remaining feet, enemy
distance, and target selection, retaining its dice and ability UI.

NPC routines are defined by the model using set_npc_schedule (known location IDs,
up to 12 non-overlapping daily intervals, minute-of-day, activity; overnight
intervals supported). An empty array removes a routine. On clock advancement
and scene initialization the scheduler resolves current slot and moves living
NPCs into the corresponding location, updating the scene packet. A new
occurrence is processed once, gaps retain last location, explicit overrides last
until the next interval, and combat defers routine updates. NPCs without a
schedule keep their old behavior. Explicit merchant activity shop gates shop
opening at that location during the defined interval. A clock jump reconciles the
final active interval rather than replaying every missed routine or simulating
travel between slots.

The tactical overlay is a first implementation, not full tabletop rules parity:
opportunity attacks/disengage, complete spell-area geometry/saving throws,
elevation, class-specific movement, advanced enemy behavior and all special
ability/damage authorization paths remain to be finished. Legacy spell/ability
resolution is retained; spell targets have basic range/LOS checks where routed
through attack or damage, not complete spell adjudication. Combat APIs still
use the existing client dice flow and some separate mutations. No model call
is needed to move an actor on the grid. Migration 009 is additive and versioned;
existing saves receive the usual consistent SQLite backup.
