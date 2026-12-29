CREATE TABLE IF NOT EXISTS event_embeddings (
    event_id INTEGER NOT NULL REFERENCES campaign_events(id) ON DELETE CASCADE,
    model_key TEXT NOT NULL,
    vector TEXT NOT NULL,
    PRIMARY KEY(event_id,model_key)
);
CREATE TABLE IF NOT EXISTS world_actors (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('npc','faction')),
    name TEXT NOT NULL,
    npc_id TEXT REFERENCES npcs(id) ON DELETE CASCADE,
    goal TEXT NOT NULL,
    outcome TEXT NOT NULL,
    progress INTEGER NOT NULL DEFAULT 0 CHECK(progress>=0),
    duration_days INTEGER NOT NULL CHECK(duration_days BETWEEN 1 AND 90),
    resources INTEGER NOT NULL DEFAULT 10 CHECK(resources BETWEEN 0 AND 100),
    daily_cost INTEGER NOT NULL DEFAULT 1 CHECK(daily_cost BETWEEN 0 AND 10),
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','completed','paused')),
    last_day INTEGER NOT NULL,
    UNIQUE(campaign_id,kind,name),
    CHECK((kind='npc' AND npc_id IS NOT NULL) OR (kind='faction' AND npc_id IS NULL))
);
CREATE TABLE IF NOT EXISTS faction_relations (
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    actor_a TEXT NOT NULL REFERENCES world_actors(id) ON DELETE CASCADE,
    actor_b TEXT NOT NULL REFERENCES world_actors(id) ON DELETE CASCADE,
    tension INTEGER NOT NULL CHECK(tension BETWEEN -100 AND 100),
    PRIMARY KEY(campaign_id,actor_a,actor_b),
    CHECK(actor_a<actor_b)
);
CREATE TABLE IF NOT EXISTS world_clock (
    campaign_id TEXT PRIMARY KEY REFERENCES campaigns(id) ON DELETE CASCADE,
    last_day INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS check_effects (
    id TEXT PRIMARY KEY,
    campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
    player_id TEXT NOT NULL REFERENCES players(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT 'all',
    kind TEXT NOT NULL CHECK(kind IN ('advantage','disadvantage','flat','bonus_d4','penalty_d4')),
    value INTEGER NOT NULL DEFAULT 0 CHECK(value BETWEEN -10 AND 10),
    expires_day INTEGER,
    remaining_uses INTEGER CHECK(remaining_uses IS NULL OR remaining_uses>=0)
);
CREATE INDEX IF NOT EXISTS check_effects_player ON check_effects(campaign_id,player_id);
