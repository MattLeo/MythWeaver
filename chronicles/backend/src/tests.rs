//! Plays whole turns against the fake model and a real database file.

use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::sync::Arc;

use crate::db::{
    self, actions, campaign, combat, consequences, items, jobs, memory, player, quests, shop, time,
    world::{self, Match},
};
use crate::fake_llm::{router, text, tool, Fake};
use crate::llm::{agents, turn, LlmClient};
use crate::models::{CreateCampaignRequest, Player, RollResult, SendMessageRequest};

struct Game {
    pool: SqlitePool,
    llm: LlmClient,
    fake: Arc<Fake>,
    campaign: String,
    session: String,
    town: String,
    _dir: Dir,
}

/// A temporary folder that is deleted with the test.
struct Dir(std::path::PathBuf);
impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mythweaver-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Dir(path)
    }
    fn url(&self) -> String { format!("sqlite:{}/game.db", self.0.display()) }
}
impl Drop for Dir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn hero() -> CreateCampaignRequest {
    serde_json::from_value(json!({
        "name": "Test", "player_name": "Tav", "player_race": "Human", "player_sex": "female", "player_class": "Fighter",
        "player_background": "Soldier", "player_background_skill_1": "Athletics", "player_background_skill_2": "Stealth",
        "player_background_tool": "Dice", "player_background_asi": {},
        "player_stats": {"str": 15, "dex": 14, "con": 13, "int": 12, "wis": 10, "cha": 9},
        "equipment_choice": "A"
    })).unwrap()
}

async fn fake_model() -> (Arc<Fake>, LlmClient) {
    let fake = Arc::new(Fake::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fake, LlmClient::new("test".into(), "story".into(), "background".into(), Some(url)))
}

impl Game {
    async fn new() -> Game {
        let dir = Dir::new();
        let pool = db::connect(&dir.url()).await.unwrap();
        db::run_migrations(&pool).await.unwrap();
        let (fake, llm) = fake_model().await;
        let c = campaign::create_campaign(&pool, "Test").await.unwrap();
        let p = player::create_player(&pool, &c.id, &hero()).await.unwrap();
        player::seed_background_proficiencies(&pool, &c.id, &p.id, "Athletics", "Stealth", "Dice").await.unwrap();
        time::init_campaign_time(&pool, &c.id).await.unwrap();
        let s = campaign::create_session(&pool, &c.id).await.unwrap();
        let town = world::create_location(&pool, &c.id, "Eldermere", "town", "A river town.", None).await.unwrap();
        sqlx::query("UPDATE players SET current_location_id = ?").bind(&town.id).execute(&pool).await.unwrap();
        Game { pool, llm, fake, campaign: c.id, session: s.id, town: town.id, _dir: dir }
    }

    async fn npc(&self, name: &str, role: Option<&str>, disposition: &str) -> String {
        world::create_npc(&self.pool, &self.campaign, name, None, None, "A person.", None, disposition,
            Some(&self.town), role).await.unwrap().id
    }

    fn story(&self, blocks: Value) { self.fake.story.lock().unwrap().push_back(blocks); }
    fn background(&self, answer: Value) {
        self.fake.background.lock().unwrap().push_back(json!([text(&answer.to_string())]));
    }

    async fn send(&self, id: &str, content: &str, roll: Option<i64>) -> anyhow::Result<Value> {
        turn::play(&self.pool, &self.llm, &SendMessageRequest {
            campaign_id: self.campaign.clone(), session_id: self.session.clone(), content: content.into(),
            game_state: None, turn_id: Some(id.into()),
            roll_result: roll.map(|r| RollResult { die: "d20".into(), result: r, skill: None, dc: Some(1) }),
        }).await
    }

    /// Runs background jobs until none are due.
    async fn settle(&self) {
        while let Some(job) = jobs::next(&self.pool).await.unwrap() {
            agents::run(&self.pool, &self.llm, &job).await;
        }
    }

    async fn player(&self) -> Player {
        player::get_player_by_campaign(&self.pool, &self.campaign).await.unwrap().unwrap()
    }
    /// All coins together, in gold.
    async fn wealth(&self) -> i64 {
        let p = self.player().await;
        p.platinum * 10 + p.gold
    }
    async fn count(&self, sql: &str) -> i64 { sqlx::query_scalar(sql).fetch_one(&self.pool).await.unwrap() }
    fn requests(&self) -> Vec<Value> { self.fake.requests.lock().unwrap().clone() }
    /// The scene packet sent with the latest turn.
    fn packet(&self) -> String {
        let r = self.requests().into_iter().filter(|r| r["output_config"].is_null()).last().unwrap();
        r["messages"].as_array().unwrap().iter().rev()
            .find_map(|m| m["content"][0]["text"].as_str().filter(|t| t.starts_with("SCENE PACKET")).map(str::to_string)).unwrap()
    }
}

fn record(changes: Value) -> Value {
    let mut all = json!({"facts": [], "new_npcs": [], "npc_changes": [], "quest_updates": [], "new_quests": [], "actions": []});
    for (k, v) in changes.as_object().unwrap() { all[k] = v.clone(); }
    all
}

fn goblin(name: &str, npc_id: Option<&str>) -> Value {
    json!({"enemy_name": name, "npc_id": npc_id, "enemy_hp": 5, "enemy_ac": 5, "enemy_damage_die": "d4",
           "enemy_damage_type": "slashing", "enemy_type": "humanoid_basic"})
}

#[tokio::test]
async fn a_failed_turn_saves_nothing_and_a_retry_does_not_repeat() {
    let g = Game::new().await;
    let gold = g.wealth().await;
    let pay = || tool("update_currency", json!({"gold": 25}));
    g.story(json!([pay()]));
    g.story(Value::Null);   // the API fails after the money was paid
    assert!(g.send("t1", "I take the reward", None).await.is_err());
    assert_eq!(g.wealth().await, gold);
    assert_eq!(g.count("SELECT COUNT(*) FROM messages").await, 0);

    g.story(json!([pay()]));
    g.story(json!([text("Coins change hands.\n\n[STATE:dialogue]")]));
    let first = g.send("t1", "I take the reward", None).await.unwrap();
    assert_eq!(first["content"], "Coins change hands.");
    assert_eq!(first["new_state"], "dialogue");
    assert_eq!(g.wealth().await, gold + 25);

    let calls = g.requests().len();
    assert_eq!(g.send("t1", "I take the reward", None).await.unwrap(), first);
    assert_eq!(g.requests().len(), calls);
    assert_eq!(g.wealth().await, gold + 25);
    assert_eq!(g.count("SELECT COUNT(*) FROM messages").await, 2);
}

#[tokio::test]
async fn code_decides_rolls_and_the_turn_resumes_where_it_stopped() {
    let g = Game::new().await;
    g.story(json!([
        {"type": "thinking", "thinking": "", "signature": "sig"},
        text("You crouch low."),
        tool("request_roll", json!({"die": "d20", "skill": "Stealth", "dc": 15, "reason": "The guard is alert"})),
        tool("update_currency", json!({"gold": 1})),
        tool("request_roll", json!({"die": "d20", "skill": "Perception", "dc": 10, "reason": "extra"})),
    ]));
    let paused = g.send("t1", "I sneak past", None).await.unwrap();
    assert_eq!(paused["type"], "roll_request");
    assert_eq!(paused["opening_narrative"], "You crouch low.");
    // Dexterity 14 is +2, and the background gives Stealth proficiency, +2.
    assert_eq!(paused["roll"]["modifier"], 4, "{paused}");
    // Asking again before rolling, such as after a reload, returns the same roll.
    assert_eq!(g.send("t1", "I sneak past", None).await.unwrap(), paused);

    // The API fails once after the roll. The same roll can be sent again.
    g.story(Value::Null);
    assert!(g.send("t1", "I rolled", Some(11)).await.is_err());
    g.story(json!([text("The guard yawns.\n[STATE:exploration]")]));
    let done = g.send("t1", "I rolled", Some(11)).await.unwrap();
    assert_eq!(done["content"], "The guard yawns.");

    let requests = g.requests();
    let (first, last) = (&requests[0], requests.last().unwrap());
    let results = last["messages"].as_array().unwrap().last().unwrap()["content"].as_array().unwrap().clone();
    assert_eq!(results.len(), 3, "every tool call needs a result");
    let verdict: Value = serde_json::from_str(results[2]["content"].as_str().unwrap()).unwrap();
    // The browser claimed a difficulty of 1. The backend used its own.
    assert_eq!((verdict["verdict"].as_str(), verdict["total"].as_i64(), verdict["dc"].as_i64()), (Some("SUCCESS"), Some(15), Some(15)));
    // Thinking blocks are only valid if everything before them is unchanged.
    assert_eq!(first["system"], last["system"]);
    assert_eq!(first["tools"], last["tools"]);
    assert_eq!(without_marks(&first["messages"][0]), without_marks(&last["messages"][0]));
    assert_eq!(last["messages"][1]["content"][0]["signature"], "sig");

    let lines: Vec<String> = sqlx::query_scalar("SELECT content FROM messages ORDER BY rowid").fetch_all(&g.pool).await.unwrap();
    assert_eq!(lines, ["I sneak past", "You crouch low.", "[Stealth: 11 +4 = 15 vs DC 15. Success]", "The guard yawns."]);
}

fn without_marks(message: &Value) -> Value {
    let mut m = message.clone();
    for b in m["content"].as_array_mut().unwrap() { b.as_object_mut().unwrap().remove("cache_control"); }
    m
}

#[tokio::test]
async fn the_lead_in_is_shown_when_the_reply_has_no_prose() {
    let g = Game::new().await;
    g.story(json!([tool("request_roll", json!({"die": "d20", "skill": "Arcana", "dc": 10, "reason": "Runes", "lead_in": "The runes glow."}))]));
    assert_eq!(g.send("t1", "I read the runes", None).await.unwrap()["opening_narrative"], "The runes glow.");
}

#[tokio::test]
async fn moving_on_without_rolling_abandons_the_roll() {
    let g = Game::new().await;
    g.send("t1", "/roll Stealth 12", None).await.unwrap();
    g.send("t2", "I walk away instead", None).await.unwrap();
    assert!(g.send("t1", "I rolled", Some(20)).await.is_err());
}

#[tokio::test]
async fn a_failed_tool_is_reported_and_undone() {
    let g = Game::new().await;
    g.story(json!([tool("update_currency", json!({"gold": -100000})), tool("move_player", json!({"location_id": "nowhere"}))]));
    g.story(json!([text("You are too poor.\n[STATE:dialogue]")]));
    g.send("t1", "I buy the castle", None).await.unwrap();
    let last = g.requests().pop().unwrap();
    let results = last["messages"].as_array().unwrap().last().unwrap()["content"].as_array().unwrap().clone();
    assert!(results.iter().all(|r| r["is_error"] == true), "{results:?}");
    assert_eq!(g.player().await.current_location_id, Some(g.town.clone()));
}

#[tokio::test]
async fn a_shop_opens_from_exploration() {
    let g = Game::new().await;
    let r = g.send("t1", "/shop", None).await.unwrap();
    assert_eq!((r["needs_shop"].as_bool(), r["new_state"].as_str()), (Some(true), Some("shopping")));
    assert!(shop::get_active_shop(&g.pool, &g.campaign).await.unwrap().is_some());
}

#[tokio::test]
async fn a_state_tag_without_the_tool_is_corrected() {
    let g = Game::new().await;
    g.story(json!([text("Mira shows her wares.\n[STATE:shopping]")]));
    g.story(json!([tool("open_shop", json!({"shop_name": "Mira's", "shop_type": "general",
        "items": [{"name": "Rope", "description": "Long.", "item_type": "wondrous", "price_gp": 1, "quantity": 1}]}))]));
    g.story(json!([text("[STATE:shopping]")]));
    let r = g.send("t1", "I look at the goods", None).await.unwrap();
    assert_eq!((r["needs_shop"].as_bool(), r["content"].as_str()), (Some(true), Some("Mira shows her wares.")));
}

#[tokio::test]
async fn a_long_rest_restores_health_and_abilities_and_moves_the_clock_once() {
    let g = Game::new().await;
    let p = g.player().await;
    world::create_ability(&g.pool, &g.campaign, "player", &p.id, "Second Wind", None, 2, "short_rest").await.unwrap();
    world::create_ability(&g.pool, &g.campaign, "player", &p.id, "Luck", None, 1, "long_rest").await.unwrap();
    sqlx::query("UPDATE abilities SET current_uses = 0").execute(&g.pool).await.unwrap();
    sqlx::query("UPDATE players SET current_hp = 1").execute(&g.pool).await.unwrap();
    let before = time::now_step(&g.pool, &g.campaign).await.unwrap();
    g.send("t1", r#"/tool rest {"rest_type": "long"}"#, None).await.unwrap();
    assert_eq!(g.player().await.current_hp, p.max_hp);
    assert_eq!(g.count("SELECT COUNT(*) FROM abilities WHERE current_uses < max_uses").await, 0);
    assert_eq!(time::now_step(&g.pool, &g.campaign).await.unwrap(), before + 8);
}

/// Matt's example: kill a merchant, and the town reacts now and later.
#[tokio::test]
async fn killing_a_merchant_changes_the_town() {
    let g = Game::new().await;
    let mira = g.npc("Mira Thornfield", Some("merchant"), "friendly").await;
    let holt = g.npc("Captain Holt", Some("guard"), "neutral").await;
    g.story(json!([tool("start_combat", json!({"started_by": "player", "enemies": [goblin("Mira", Some(&mira))]}))]));
    g.story(json!([text("You draw your blade.\n[STATE:combat]")]));
    let r = g.send("t1", "I attack Mira", None).await.unwrap();
    assert_eq!(r["needs_initiative"], true);
    g.settle().await;

    sqlx::query("UPDATE combat_enemies SET current_hp = 0, is_alive = 0").execute(&g.pool).await.unwrap();
    combat::end_combat(&g.pool, &g.campaign, "victory").await.unwrap();
    assert!(!world::get_npc(&g.pool, &mira).await.unwrap().unwrap().is_alive);
    let event = actions::recent(&g.pool, &g.campaign).await.unwrap().remove(0);
    assert_eq!((event.score, event.status.as_str()), (Some(11), "queued"), "{:?}", event.score_detail);

    let entry = |effect: &str, amount: i64, npc: &str, disposition: &str, delay: i64| json!({
        "effect": effect, "npc_id": npc, "amount": amount, "disposition": disposition,
        "description": format!("The {effect} after Mira's death."), "delay_days": delay, "length_days": 10});
    // The first answer names someone who does not exist, so it is sent back.
    g.background(json!({"consequences": [entry("price_change", 500, "", "unchanged", 0), entry("disposition_change", 0, "nobody", "hostile", 0)]}));
    g.background(json!({"consequences": [
        entry("price_change", 500, "", "unchanged", 0),
        entry("shortage", 40, "", "unchanged", 3),
        entry("disposition_change", 0, &holt, "hostile", 1),
        entry("investigation", 0, "", "unchanged", 1),
    ]}));
    g.settle().await;
    assert_eq!(g.count("SELECT COUNT(*) FROM consequences").await, 4);

    // At once: prices, held to the limit of 50%.
    g.send("t2", "/shop", None).await.unwrap();
    let dagger: i64 = sqlx::query_scalar("SELECT price_gp FROM shop_items WHERE name = 'Dagger' ORDER BY rowid DESC").fetch_one(&g.pool).await.unwrap();
    assert_eq!(dagger, 3);
    assert_eq!(world::get_npc(&g.pool, &holt).await.unwrap().unwrap().disposition, "neutral");

    // Later: the guard turns, and the investigation closes in.
    time::advance_time(&g.pool, &g.campaign, 8, "travel").await.unwrap();
    assert_eq!(world::get_npc(&g.pool, &holt).await.unwrap().unwrap().disposition, "hostile");
    g.send("t3", "I look around", None).await.unwrap();
    assert!(g.packet().contains("An investigation has begun"), "{}", g.packet());
    time::advance_time(&g.pool, &g.campaign, 16, "travel").await.unwrap();
    g.send("t4", "I ask about Mira", None).await.unwrap();
    let packet = g.packet();
    assert!(packet.contains("STAGE A CONFRONTATION NOW"), "{packet}");
    assert!(packet.contains("Goods are short here, about 40%"), "{packet}");
    assert!(packet.contains("DEAD"), "{packet}");

    let inquiry = consequences::unfinished(&g.pool, &g.campaign).await.unwrap().into_iter().find(|c| c.effect_type == "investigation").unwrap();
    g.send("t5", &format!(r#"/tool resolve_consequence {{"consequence_id": "{}", "outcome": "The player paid a fine."}}"#, inquiry.id), None).await.unwrap();
    g.send("t6", "I leave", None).await.unwrap();
    assert!(!g.packet().contains("CONFRONTATION"));
}

#[tokio::test]
async fn the_chronicler_records_facts_and_cannot_invent_them() {
    let g = Game::new().await;
    let mira = g.npc("Mira", Some("merchant"), "friendly").await;
    let old = memory::record(&g.pool, &g.campaign, memory::NewFact::new("code", "npc", Some(&mira), "Mira", "Mira is unmarried.")).await.unwrap();
    g.story(json!([text("Mira’s smile fades. “I married Doran last spring,” she says. Behind her, old Wenna sweeps the floor.\n[STATE:dialogue]")]));
    let fact = |content: &str, supersedes: i64, quote: &str| json!({"subject_type": "npc", "subject_id": mira, "subject_name": "Mira",
        "content": content, "importance": 2, "known_to_player": true, "supersedes": supersedes, "quote": quote});
    let good = fact("Mira married Doran last spring.", old, "\"I married Doran last spring,\"");
    let death = json!({"npc_id": mira, "disposition": "unchanged", "died": true, "quote": "sweeps the floor"});
    let wenna = json!({"name": "Wenna", "description": "An old sweeper.", "occupation": "sweeper", "role": "other",
        "disposition": "neutral", "is_with_player": true, "quote": "old Wenna sweeps the floor"});
    // Both tries include an invented quote and a death the text does not name.
    for _ in 0..2 {
        g.background(record(json!({"facts": [good, fact("Mira hates the player.", 0, "she loathes you")],
            "npc_changes": [death], "new_npcs": [wenna]})));
    }
    g.send("t1", "Are you married?", None).await.unwrap();
    g.settle().await;

    let facts: Vec<String> = memory::about(&g.pool, &g.campaign, &mira, 10).await.unwrap().into_iter().map(|f| f.content).collect();
    assert_eq!(facts, ["Mira married Doran last spring."]);
    assert!(world::get_npc(&g.pool, &mira).await.unwrap().unwrap().is_alive);
    assert!(matches!(world::find_npc(&g.pool, &g.campaign, "wenna").await.unwrap(), Match::One(_)));
    let detail: String = sqlx::query_scalar("SELECT detail FROM jobs WHERE kind = 'chronicle'").fetch_one(&g.pool).await.unwrap();
    assert!(detail.contains("she loathes you"), "{detail}");

    // Recalled much later, from somewhere else, without the model asking for it.
    sqlx::query("UPDATE players SET current_location_id = NULL").execute(&g.pool).await.unwrap();
    g.send("t2", "I write to Mira's husband", None).await.unwrap();
    assert!(g.packet().contains("Mira married Doran last spring."));
    assert!(!g.packet().contains("unmarried"));
}

#[tokio::test]
async fn a_theft_told_only_in_prose_is_noticed() {
    let g = Game::new().await;
    g.send("t1", "/action theft I slip the silver locket off the counter", None).await.unwrap();
    g.settle().await;
    let event = actions::recent(&g.pool, &g.campaign).await.unwrap().remove(0);
    assert_eq!((event.event_type.as_str(), event.status.as_str()), ("theft", "processed"));
    assert_eq!(g.count("SELECT COUNT(*) FROM consequences WHERE status = 'active'").await, 2);
}

#[tokio::test]
async fn finishing_a_quest_counts_once() {
    let g = Game::new().await;
    let mira = g.npc("Mira", None, "friendly").await;
    let q = quests::create(&g.pool, &g.campaign, "quest", "Find the locket", "It was stolen.", Some(&mira), None, "storyteller").await.unwrap();
    g.send("t0", "Hello", None).await.unwrap();
    assert!(g.packet().contains("Find the locket"));
    g.settle().await;
    // The storyteller closes it with its tool, and the chronicler reports it too.
    g.background(record(json!({"quest_updates": [{"quest_id": q.id, "status": "completed", "note": "Returned.", "quote": "I return the locket"}]})));
    g.story(json!([tool("update_quest", json!({"quest_id": q.id, "status": "completed", "note": "The locket is back."}))]));
    g.story(json!([text("She weeps.\n[STATE:dialogue]")]));
    g.send("t1", "I return the locket", None).await.unwrap();
    g.settle().await;
    assert_eq!(g.count("SELECT COUNT(*) FROM action_events WHERE event_type = 'quest_completed'").await, 1);
}

#[tokio::test]
async fn sessions_end_with_a_chapter_and_the_next_one_remembers() {
    let g = Game::new().await;
    // Longer than the old limit, with characters that take several bytes.
    let long = format!("[STATE:exploration]{}", "“Aye,” she said — ".repeat(900));
    g.story(json!([text(&long)]));
    g.send("t1", "I listen", None).await.unwrap();
    campaign::end_session(&g.pool, &g.session).await.unwrap();
    turn::queue_archive(&g.pool, &g.campaign, 1, 0).await.unwrap();
    g.settle().await;
    assert_eq!(memory::chapters(&g.pool, &g.campaign).await.unwrap().len(), 1);
    // Ending again with nothing new adds no chapter.
    turn::queue_archive(&g.pool, &g.campaign, 1, 0).await.unwrap();
    g.settle().await;
    assert_eq!(memory::chapters(&g.pool, &g.campaign).await.unwrap().len(), 1);

    let next = Game { session: campaign::create_session(&g.pool, &g.campaign).await.unwrap().id, ..g };
    next.send("t2", "I wake up", None).await.unwrap();
    assert!(next.packet().contains("The player tested the game"));
    let sent = next.requests().pop().unwrap()["messages"].as_array().unwrap().len();
    assert_eq!(sent, 3, "the earlier session's messages are still in the history");
}

#[tokio::test]
async fn long_stories_are_archived_and_history_stays_cacheable() {
    let g = Game::new().await;
    let mut prefixes = vec![];
    for i in 0..40 {
        g.send(&format!("t{i}"), &format!("Step {i}"), None).await.unwrap();
        g.settle().await;
        let story: Vec<_> = g.requests().into_iter().filter(|r| r["output_config"].is_null()).collect();
        let messages = story.last().unwrap()["messages"].as_array().unwrap().clone();
        assert!(messages.len() <= 52, "{}", messages.len());
        assert_eq!(messages[0]["role"], "user");
        prefixes.push(messages[0]["content"][0]["text"].clone());
    }
    prefixes.dedup();
    assert!(prefixes.len() <= 4, "the start of the history moved {} times", prefixes.len());
    assert!(memory::chapters(&g.pool, &g.campaign).await.unwrap().len() >= 2);
}

#[tokio::test]
async fn deleting_a_campaign_leaves_nothing_behind() {
    let g = Game::new().await;
    let other = campaign::create_campaign(&g.pool, "Other").await.unwrap();
    let mira = g.npc("Mira", Some("merchant"), "friendly").await;
    quests::create(&g.pool, &g.campaign, "promise", "Come back", "", Some(&mira), None, "storyteller").await.unwrap();
    g.send("t1", "/shop", None).await.unwrap();
    g.send("t2", "/combat", None).await.unwrap();
    g.send("t3", "/action theft I take the purse from the table", None).await.unwrap();
    g.settle().await;
    let dagger = items::create_item(&g.pool, &g.campaign, &json!({"name": "Dagger", "description": "Sharp.", "item_type": "weapon"})).await.unwrap();
    items::give_item(&g.pool, &dagger.id, "player", &g.player().await.id).await.unwrap();
    campaign::delete_campaign(&g.pool, &g.campaign).await.unwrap();

    let tables: Vec<String> = sqlx::query_scalar("SELECT m.name FROM sqlite_master m WHERE m.type = 'table'
        AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) WHERE name = 'campaign_id')").fetch_all(&g.pool).await.unwrap();
    assert!(tables.len() > 25);
    for t in tables {
        assert_eq!(g.count(&format!("SELECT COUNT(*) FROM {t}")).await, 0, "{t} still has rows");
    }
    assert!(campaign::get_campaign(&g.pool, &g.campaign).await.unwrap().is_none());
    assert!(campaign::get_campaign(&g.pool, &other.id).await.unwrap().is_some());
}

/// A save made by the first release, with the problems real ones have.
#[tokio::test]
async fn an_old_save_upgrades_with_a_backup() {
    let dir = Dir::new();
    let pool = db::connect(&dir.url()).await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/001_initial_schema.sql")).execute(&pool).await.unwrap();
    sqlx::raw_sql("
        INSERT INTO campaigns (id, name) VALUES ('c', 'Old');
        INSERT INTO sessions (id, campaign_id) VALUES ('s', 'c');
        INSERT INTO npcs (id, campaign_id, name, description, disposition, notes) VALUES
            ('n1', 'c', 'Mira', 'First.', 'friendly', 'Owes the player a favor'),
            ('n2', 'c', 'mira', 'A duplicate.', 'neutral', NULL);
        INSERT INTO world_facts (id, campaign_id, category, title, content) VALUES ('f', 'c', 'history', 'The Sundering', 'The moon broke.');
        INSERT INTO messages (id, session_id, campaign_id, role, content) VALUES ('m', 's', 'c', 'user', 'Hello');
        INSERT INTO session_summaries (id, campaign_id, session_id, summary) VALUES ('x', 'c', 's', 'The hero arrived.');
    ").execute(&pool).await.unwrap();

    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();   // a second start changes nothing
    let backups = std::fs::read_dir(&dir.0).unwrap().filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().contains("before-upgrade")).count();
    assert_eq!(backups, 1);
    assert_eq!(memory::about(&pool, "c", "n1", 5).await.unwrap().len(), 1);
    assert_eq!(memory::search(&pool, "c", "What broke the moon?", 5, false).await.unwrap().len(), 1);
    assert_eq!(memory::chapters(&pool, "c").await.unwrap()[0].last_message, 1);
    let Match::One(mira) = world::find_npc(&pool, "c", "MIRA").await.unwrap() else { panic!("Mira is ambiguous") };
    assert_eq!(mira.id, "n1");
    assert!(world::get_npc(&pool, "n2").await.unwrap().is_some());
}
