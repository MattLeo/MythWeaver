-- Durable AI turns and immutable event journal (safe to run on existing campaigns).
CREATE TABLE IF NOT EXISTS ai_turns (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    input TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('running','executing','waiting_roll','complete','abandoned')),
    checkpoint TEXT NOT NULL,
    response TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_one_pending_turn
ON ai_turns(campaign_id) WHERE status IN ('running','executing','waiting_roll');
CREATE TABLE IF NOT EXISTS campaign_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS campaign_events_lookup ON campaign_events(campaign_id,id);
CREATE VIRTUAL TABLE IF NOT EXISTS campaign_events_fts USING fts5(payload, content='campaign_events', content_rowid='id');
CREATE TRIGGER IF NOT EXISTS campaign_events_insert AFTER INSERT ON campaign_events BEGIN
    INSERT INTO campaign_events_fts(rowid,payload) VALUES(new.id,new.payload);
END;
CREATE TRIGGER IF NOT EXISTS campaign_events_delete AFTER DELETE ON campaign_events BEGIN
    INSERT INTO campaign_events_fts(campaign_events_fts,rowid,payload) VALUES('delete',old.id,old.payload);
END;
CREATE TABLE IF NOT EXISTS narrative_threads (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('open','resolved','failed')),
    UNIQUE(campaign_id,title)
);
CREATE TABLE IF NOT EXISTS scheduled_developments (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    due_day INTEGER NOT NULL,
    description TEXT NOT NULL,
    surfaced INTEGER NOT NULL DEFAULT 0
);
