-- Version 8: absolute in-game seconds, independent of wall-clock time.
-- Legacy periods are mapped to representative times on the same campaign day.
ALTER TABLE campaign_time ADD COLUMN elapsed_seconds INTEGER NOT NULL DEFAULT 28800 CHECK(elapsed_seconds>=0);
UPDATE campaign_time SET elapsed_seconds=(MAX(current_day,1)-1)*86400+CASE time_of_day
 WHEN 'dawn' THEN 21600 WHEN 'morning' THEN 28800 WHEN 'midday' THEN 43200
 WHEN 'afternoon' THEN 54000 WHEN 'dusk' THEN 64800 WHEN 'evening' THEN 72000
 WHEN 'night' THEN 79200 WHEN 'deep_night' THEN 84600 ELSE 28800 END,
 current_day=MAX(current_day,1),season=CASE ((MAX(current_day,1)-1)/90)%4 WHEN 0 THEN 'spring' WHEN 1 THEN 'summer' WHEN 2 THEN 'autumn' ELSE 'winter' END;
-- Translate old step timestamps using the same mapping. Preserve exact campaign
-- day and representative time rather than interpreting old steps as wall time.
ALTER TABLE story_consequences RENAME COLUMN due_step TO due_seconds;
ALTER TABLE story_consequences RENAME COLUMN end_step TO end_seconds;
UPDATE story_consequences SET
 due_seconds=(due_seconds/8)*86400+CASE due_seconds%8 WHEN 0 THEN 21600 WHEN 1 THEN 28800 WHEN 2 THEN 43200 WHEN 3 THEN 54000 WHEN 4 THEN 64800 WHEN 5 THEN 72000 WHEN 6 THEN 79200 ELSE 84600 END,
 end_seconds=(end_seconds/8)*86400+CASE end_seconds%8 WHEN 0 THEN 21600 WHEN 1 THEN 28800 WHEN 2 THEN 43200 WHEN 3 THEN 54000 WHEN 4 THEN 64800 WHEN 5 THEN 72000 WHEN 6 THEN 79200 ELSE 84600 END;
ALTER TABLE chronicle_jobs RENAME COLUMN game_step TO game_seconds;
UPDATE chronicle_jobs SET game_seconds=(game_seconds/8)*86400+CASE game_seconds%8 WHEN 0 THEN 21600 WHEN 1 THEN 28800 WHEN 2 THEN 43200 WHEN 3 THEN 54000 WHEN 4 THEN 64800 WHEN 5 THEN 72000 WHEN 6 THEN 79200 ELSE 84600 END;
ALTER TABLE location_connections ADD COLUMN distance_meters INTEGER CHECK(distance_meters BETWEEN 1 AND 160000);
ALTER TABLE location_connections ADD COLUMN terrain TEXT NOT NULL DEFAULT 'normal' CHECK(terrain IN ('normal','difficult'));
ALTER TABLE scheduled_developments ADD COLUMN due_seconds INTEGER CHECK(due_seconds>=0);
UPDATE scheduled_developments SET due_seconds=(MAX(due_day,1)-1)*86400;
ALTER TABLE narrative_threads ADD COLUMN deadline_seconds INTEGER CHECK(deadline_seconds>=0);
CREATE INDEX IF NOT EXISTS scheduled_developments_clock ON scheduled_developments(campaign_id,surfaced,due_seconds);
CREATE INDEX IF NOT EXISTS narrative_deadline ON narrative_threads(campaign_id,status,deadline_seconds);
-- Preserve the last processed day for existing saves; initialize it for old
-- campaigns that have not yet run world simulation.
INSERT OR IGNORE INTO world_clock(campaign_id,last_day) SELECT campaign_id,current_day FROM campaign_time;
