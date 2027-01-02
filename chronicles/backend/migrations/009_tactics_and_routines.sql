-- Tactical combat is opt-in per encounter via presence of a battlefield row.
-- Existing encounters remain abstract and recover exactly as before.
CREATE TABLE IF NOT EXISTS battlefields (
 encounter_id TEXT PRIMARY KEY REFERENCES combat_encounters(id) ON DELETE CASCADE,
 campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
 width INTEGER NOT NULL CHECK(width BETWEEN 6 AND 30),
 height INTEGER NOT NULL CHECK(height BETWEEN 6 AND 30),
 tiles_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS battle_tokens (
 encounter_id TEXT NOT NULL REFERENCES battlefields(encounter_id) ON DELETE CASCADE,
 actor_id TEXT NOT NULL,
 name TEXT NOT NULL,
 side TEXT NOT NULL CHECK(side IN ('player','ally','enemy')),
 x INTEGER NOT NULL CHECK(x>=0),
 y INTEGER NOT NULL CHECK(y>=0),
 speed_feet INTEGER NOT NULL CHECK(speed_feet BETWEEN 0 AND 60),
 movement_left INTEGER NOT NULL CHECK(movement_left BETWEEN 0 AND 120),
 reach_feet INTEGER NOT NULL CHECK(reach_feet BETWEEN 5 AND 600),
 size INTEGER NOT NULL DEFAULT 1 CHECK(size BETWEEN 1 AND 2),
 PRIMARY KEY(encounter_id,actor_id)
);
CREATE TABLE IF NOT EXISTS npc_schedule_slots (
 id TEXT PRIMARY KEY,
 campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
 npc_id TEXT NOT NULL REFERENCES npcs(id) ON DELETE CASCADE,
 location_id TEXT NOT NULL REFERENCES locations(id) ON DELETE CASCADE,
 start_minute INTEGER NOT NULL CHECK(start_minute BETWEEN 0 AND 1439),
 end_minute INTEGER NOT NULL CHECK(end_minute BETWEEN 0 AND 1439 AND start_minute!=end_minute),
 activity TEXT NOT NULL CHECK(length(activity) BETWEEN 1 AND 80)
);
CREATE INDEX IF NOT EXISTS npc_schedule_lookup ON npc_schedule_slots(campaign_id,npc_id);
CREATE TABLE IF NOT EXISTS npc_schedule_state (
 npc_id TEXT PRIMARY KEY REFERENCES npcs(id) ON DELETE CASCADE,
 campaign_id TEXT NOT NULL REFERENCES campaigns(id) ON DELETE CASCADE,
 slot_id TEXT REFERENCES npc_schedule_slots(id) ON DELETE SET NULL,
 activity TEXT NOT NULL,
 occurrence_seconds INTEGER NOT NULL
);
