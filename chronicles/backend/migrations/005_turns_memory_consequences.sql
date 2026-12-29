-- Migration 005: turn records, fact log, quests, chapters, consequences, jobs.
-- Applied once, inside a transaction, by db::run_migrations.

-- ─── Turns ───────────────────────────────────────────────────────────────────
-- One row per player action. A retry with the same id resumes the turn and
-- never repeats it.

CREATE TABLE turns (
    id              TEXT PRIMARY KEY,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    session_id      TEXT NOT NULL REFERENCES sessions(id),
    status          TEXT NOT NULL DEFAULT 'running'
                    CHECK(status IN ('running', 'awaiting_roll', 'completed', 'failed', 'abandoned')),
    player_input    TEXT NOT NULL,
    narrative       TEXT NOT NULL DEFAULT '',  -- all prose written so far
    rolls_json      TEXT NOT NULL DEFAULT '[]',
    roll_json       TEXT,                      -- the roll the player still owes
    paused_json     TEXT,                      -- the conversation to resume after it
    response_json   TEXT,                      -- what the frontend was sent
    error           TEXT,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_turns_campaign ON turns(campaign_id, status);

-- ─── Names ───────────────────────────────────────────────────────────────────
-- One identity per person and place. If an older save holds duplicates, the
-- first one keeps the name and nothing is deleted.

CREATE TABLE entity_aliases (
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    entity_type     TEXT NOT NULL CHECK(entity_type IN ('npc', 'location')),
    entity_id       TEXT NOT NULL,
    alias           TEXT NOT NULL,
    alias_norm      TEXT NOT NULL,
    PRIMARY KEY (campaign_id, entity_type, alias_norm)
);
CREATE INDEX idx_aliases_entity ON entity_aliases(entity_id);

INSERT OR IGNORE INTO entity_aliases (campaign_id, entity_type, entity_id, alias, alias_norm)
    SELECT campaign_id, 'npc', id, name, lower(trim(name)) FROM npcs ORDER BY rowid;
INSERT OR IGNORE INTO entity_aliases (campaign_id, entity_type, entity_id, alias, alias_norm)
    SELECT campaign_id, 'location', id, name, lower(trim(name)) FROM locations ORDER BY rowid;

ALTER TABLE npcs ADD COLUMN role TEXT;               -- see world::NPC_ROLES
ALTER TABLE items ADD COLUMN acquired_how TEXT;      -- bought, found, gifted, stolen, reward
ALTER TABLE items ADD COLUMN acquired_from TEXT;     -- npc id
ALTER TABLE combat_enemies ADD COLUMN npc_id TEXT;
ALTER TABLE combat_encounters ADD COLUMN started_by TEXT;   -- player, enemy
ALTER TABLE combat_encounters ADD COLUMN location_id TEXT;

-- ─── Quests and promises ─────────────────────────────────────────────────────

CREATE TABLE quests (
    id              TEXT PRIMARY KEY,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    kind            TEXT NOT NULL DEFAULT 'quest' CHECK(kind IN ('quest', 'promise', 'debt')),
    title           TEXT NOT NULL,
    description     TEXT NOT NULL DEFAULT '',
    giver_npc_id    TEXT REFERENCES npcs(id),
    status          TEXT NOT NULL DEFAULT 'open'
                    CHECK(status IN ('open', 'completed', 'failed', 'abandoned')),
    created_day     INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_quests_campaign ON quests(campaign_id, status);

-- ─── Fact log ────────────────────────────────────────────────────────────────
-- Only ever added to. When a fact changes, the old row is marked superseded.

CREATE TABLE memory_events (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    subject_type    TEXT NOT NULL
                    CHECK(subject_type IN ('npc', 'location', 'player', 'item', 'quest', 'faction', 'world')),
    subject_id      TEXT,
    subject_name    TEXT NOT NULL,
    attribute       TEXT,            -- set when a subject has only one current value of it
    content         TEXT NOT NULL,
    importance      INTEGER NOT NULL DEFAULT 2 CHECK(importance BETWEEN 1 AND 3),
    known_to_player INTEGER NOT NULL DEFAULT 1,
    game_day        INTEGER NOT NULL DEFAULT 1,
    turn_id         TEXT,
    quote           TEXT,
    source          TEXT NOT NULL CHECK(source IN ('code', 'storyteller', 'chronicler', 'import')),
    superseded_by   INTEGER REFERENCES memory_events(id),
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_memory_subject ON memory_events(campaign_id, subject_id, superseded_by);

CREATE VIRTUAL TABLE memory_fts USING fts5(subject_name, content, tokenize = 'porter unicode61');
CREATE TRIGGER memory_events_ai AFTER INSERT ON memory_events BEGIN
    INSERT INTO memory_fts(rowid, subject_name, content)
    VALUES (new.id, new.subject_name, new.content);
END;
CREATE TRIGGER memory_events_ad AFTER DELETE ON memory_events BEGIN
    DELETE FROM memory_fts WHERE rowid = old.id;
END;

INSERT INTO memory_events (campaign_id, subject_type, subject_name, content, source, created_at)
    SELECT campaign_id, 'world', title, content, 'import', created_at FROM world_facts ORDER BY rowid;
INSERT INTO memory_events (campaign_id, subject_type, subject_id, subject_name, content, source, created_at)
    SELECT campaign_id, 'npc', id, name, notes, 'import', updated_at
    FROM npcs WHERE notes IS NOT NULL AND trim(notes) != '';

-- ─── Chapters ────────────────────────────────────────────────────────────────
-- Summaries of message ranges. Never rewritten, and rebuildable from messages.

CREATE TABLE chapters (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    session_id      TEXT REFERENCES sessions(id),
    headline        TEXT NOT NULL,
    summary         TEXT NOT NULL,
    last_message    INTEGER NOT NULL DEFAULT 0,  -- messages.rowid covered up to
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_chapters_campaign ON chapters(campaign_id);

INSERT INTO chapters (campaign_id, session_id, headline, summary, last_message, created_at)
    SELECT s.campaign_id, s.session_id, substr(s.summary, 1, 160), s.summary,
           COALESCE((SELECT MAX(m.rowid) FROM messages m WHERE m.session_id = s.session_id), 0),
           s.created_at
    FROM session_summaries s ORDER BY s.rowid;

-- ─── Significant actions and their consequences ──────────────────────────────

CREATE TABLE action_events (
    id              TEXT PRIMARY KEY,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    turn_id         TEXT,
    event_type      TEXT NOT NULL,
    target_npc_id   TEXT REFERENCES npcs(id),
    target_name     TEXT,
    location_id     TEXT REFERENCES locations(id),  -- the settlement, for reputation
    deliberate      INTEGER NOT NULL DEFAULT 1,
    succeeded       INTEGER NOT NULL DEFAULT 1,
    witnessed       INTEGER NOT NULL DEFAULT 0,
    provoked        INTEGER NOT NULL DEFAULT 0,     -- the target attacked first
    was_hostile     INTEGER NOT NULL DEFAULT 0,     -- before the event
    scale           INTEGER NOT NULL DEFAULT 0,
    description     TEXT NOT NULL,
    quote           TEXT,
    source          TEXT NOT NULL CHECK(source IN ('code', 'chronicler')),
    score           INTEGER,
    score_detail    TEXT,
    status          TEXT NOT NULL DEFAULT 'new'
                    CHECK(status IN ('new', 'below_threshold', 'queued', 'processed', 'failed')),
    game_step       INTEGER NOT NULL,
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_action_events ON action_events(campaign_id, status);

CREATE TABLE consequences (
    id              TEXT PRIMARY KEY,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    event_id        TEXT REFERENCES action_events(id),
    effect_type     TEXT NOT NULL
                    CHECK(effect_type IN ('story', 'price_change', 'shortage', 'disposition_change', 'investigation')),
    location_id     TEXT REFERENCES locations(id),
    npc_id          TEXT REFERENCES npcs(id),
    amount          INTEGER NOT NULL DEFAULT 0,     -- percent
    disposition     TEXT,
    description     TEXT NOT NULL,
    due_step        INTEGER NOT NULL,
    end_step        INTEGER NOT NULL,
    status          TEXT NOT NULL DEFAULT 'pending'
                    CHECK(status IN ('pending', 'active', 'ended')),
    stage           INTEGER NOT NULL DEFAULT 0,
    outcome         TEXT,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_consequences ON consequences(campaign_id, status);

-- ─── Background jobs ─────────────────────────────────────────────────────────
-- Kept in the database so a crash or restart neither loses nor repeats one.

CREATE TABLE jobs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    campaign_id     TEXT NOT NULL REFERENCES campaigns(id),
    kind            TEXT NOT NULL CHECK(kind IN ('chronicle', 'consequence', 'archive')),
    ref_id          TEXT NOT NULL,
    status          TEXT NOT NULL DEFAULT 'queued'
                    CHECK(status IN ('queued', 'running', 'done', 'failed')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    run_after       TEXT NOT NULL DEFAULT (datetime('now')),
    detail          TEXT,            -- last error, or what was rejected
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at      TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE(kind, ref_id)
);
CREATE INDEX idx_jobs_status ON jobs(status, run_after);
