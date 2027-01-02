-- Additive Opus-inspired storyteller framework. Do not replace existing GPT turns.
CREATE TABLE IF NOT EXISTS chronicle_jobs (
    turn_id TEXT PRIMARY KEY REFERENCES ai_turns(id) ON DELETE CASCADE,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    location_id TEXT REFERENCES locations(id) ON DELETE SET NULL,
    game_step INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','running','done','failed')),
    attempts INTEGER NOT NULL DEFAULT 0,
    available_at INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE INDEX IF NOT EXISTS chronicle_jobs_ready ON chronicle_jobs(status,available_at);
CREATE TABLE IF NOT EXISTS chronicle_facts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL REFERENCES ai_turns(id) ON DELETE CASCADE,
    subject_kind TEXT NOT NULL CHECK(subject_kind IN ('npc','location','player','world')),
    subject_id TEXT NOT NULL,
    content TEXT NOT NULL,
    evidence TEXT NOT NULL,
    importance INTEGER NOT NULL CHECK(importance BETWEEN 1 AND 5),
    UNIQUE(campaign_id,turn_id,subject_kind,subject_id,content)
);
CREATE INDEX IF NOT EXISTS chronicle_subject ON chronicle_facts(campaign_id,subject_id,id);
CREATE TABLE IF NOT EXISTS story_chapters (
    turn_id TEXT PRIMARY KEY REFERENCES ai_turns(id) ON DELETE CASCADE,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    summary TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS story_consequences (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL REFERENCES ai_turns(id) ON DELETE CASCADE,
    location_id TEXT REFERENCES locations(id) ON DELETE CASCADE,
    npc_id TEXT REFERENCES npcs(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('story','price_change','shortage','disposition_change','investigation')),
    description TEXT NOT NULL,
    evidence TEXT NOT NULL,
    amount INTEGER NOT NULL DEFAULT 0 CHECK(amount BETWEEN -75 AND 75),
    disposition TEXT,
    due_step INTEGER NOT NULL,
    end_step INTEGER NOT NULL,
    stage INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','active','ended')),
    UNIQUE(turn_id,kind)
);
CREATE INDEX IF NOT EXISTS story_consequences_clock ON story_consequences(campaign_id,status,due_step);
