use axum::{
    routing::{get, post},
    Router,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tower_http::cors::{Any, CorsLayer};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
mod api;
mod db;
mod llm;
mod models;
mod rules;
mod tools;
#[cfg(test)]
#[allow(dead_code)]
mod fake_llm;
#[cfg(test)]
mod tests;
use llm::LlmClient;
pub struct AppState {
    pub pool: sqlx::SqlitePool,
    pub llm: LlmClient,
    /// One lock per campaign, so two turns never run at once in the same story.
    pub turn_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Tells the background worker that there is something to do.
    pub wake_worker: Arc<Notify>,
}

impl AppState {
    pub fn turn_lock(&self, campaign_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.turn_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.entry(campaign_id.to_string()).or_default().clone()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "mythweaver=debug,tower_http=info".into()),
        ))
        .with(tracing_subscriber::fmt::layer())
        .init();
    let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        format!("sqlite:{}/data/mythweaver.db", exe_dir.display())
    });
    let api_key = std::env::var("ANTHROPIC_API_KEY")
        .expect("ANTHROPIC_API_KEY must be set");
    let storyteller = env_or("LLM_MODEL", llm::DEFAULT_STORYTELLER);
    let background = env_or("LLM_BACKGROUND_MODEL", llm::DEFAULT_BACKGROUND);
    let base_url = std::env::var("ANTHROPIC_BASE_URL").ok().filter(|v| !v.trim().is_empty());
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3001".to_string())
        .parse::<u16>()
        .unwrap_or(3001);
    let pool = db::connect(&database_url).await?;
    db::run_migrations(&pool).await?;
    let llm = LlmClient::new(api_key, storyteller, background, base_url);
    let wake_worker = Arc::new(Notify::new());
    tokio::spawn(llm::agents::work(pool.clone(), llm.clone(), wake_worker.clone()));
    let app_state = Arc::new(AppState { pool, llm, turn_locks: Mutex::default(), wake_worker });
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    let app = Router::new()
        .route("/health", get(health_check))

        // ── Campaigns ────────────────────────────────────────────────────────
        .route("/api/campaigns", get(api::list_campaigns).post(api::create_campaign))
        .route("/api/campaigns/:id", get(api::get_campaign_state).delete(api::delete_campaign))
        .route("/api/campaigns/:id/player-state", get(api::get_player_state))
        .route("/api/campaigns/:id/level-up", post(api::level_up))
        .route("/api/campaigns/:id/notes", get(api::get_notes_handler).put(api::update_notes_handler))

        // ── Sessions ─────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/session", post(api::start_session))
        .route("/api/campaigns/:campaign_id/sessions/:session_id/end", post(api::end_session))
        .route("/api/campaigns/:campaign_id/sessions/:session_id/messages", get(api::get_session_messages))

        // ── Messaging ────────────────────────────────────────────────────────
        .route("/api/message", post(api::send_message))

        // ── Combat ───────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/combat", get(api::get_combat_state_handler))
        .route("/api/campaigns/:id/combat/initiative", post(api::submit_initiative))
        .route("/api/campaigns/:id/combat/target", post(api::set_combat_target))
        .route("/api/campaigns/:id/combat/attack", post(api::resolve_attack))
        .route("/api/campaigns/:id/combat/damage", post(api::resolve_damage))
        .route("/api/campaigns/:id/combat/ability", post(api::use_combat_ability))
        .route("/api/campaigns/:id/combat/end-turn", post(api::end_combat_turn))
        .route("/api/campaigns/:id/combat/flee", post(api::flee_combat))
        .route("/api/campaigns/:id/combat/end", post(api::end_combat_handler))
        .route("/api/campaigns/:id/combat/process-start", post(api::process_initial_turns))

        // ── Shop ─────────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/shop", get(api::get_shop_state))
        .route("/api/campaigns/:id/shop/buy", post(api::buy_item))
        .route("/api/campaigns/:id/shop/sell", post(api::sell_item))
        .route("/api/campaigns/:id/shop/close", post(api::close_shop))

        // ── Inventory ────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/inventory/equip", post(api::equip_item_handler))
        .route("/api/campaigns/:id/inventory/unequip", post(api::unequip_item_handler))
        .route("/api/campaigns/:id/inventory/delete", post(api::delete_item_handler))

        // ── Spells ───────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/spells", get(api::get_known_spells_handler))
        .route("/api/campaigns/:id/spells/castable", get(api::get_castable_spells_handler))
        .route("/api/campaigns/:id/spells/learn", post(api::learn_spell_handler))
        .route("/api/campaigns/:id/spells/forget", post(api::forget_spell_handler))
        .route("/api/campaigns/:id/spells/cast", post(api::cast_spell_handler))
        .route("/api/campaigns/:id/spells/search", post(api::search_spells_handler))
        .route("/api/campaigns/:id/spells/slots", get(api::get_spell_slots_handler))
        .route("/api/campaigns/:id/spells/slots/seed", post(api::seed_ek_slots_handler))
        .route("/api/campaigns/:id/bonus-damage", post(api::apply_bonus_damage_handler))
        .route("/api/campaigns/:id/spells/browse", get(api::browse_spells_handler))
        .route("/api/spells/browse/:class_name", get(api::browse_class_spells_handler))

        // ── Concentration ────────────────────────────────────────────────────
        .route("/api/campaigns/:id/concentration", get(api::get_concentration_handler))
        .route("/api/campaigns/:id/concentration/drop", post(api::drop_concentration_handler))

        // ── War Bond ─────────────────────────────────────────────────────────
        .route("/api/campaigns/:id/war-bonds", get(api::get_war_bonds_handler))
        .route("/api/campaigns/:id/war-bonds/create", post(api::create_war_bond_handler))
        .route("/api/campaigns/:id/war-bonds/break", post(api::break_war_bond_handler))
        .route("/api/campaigns/:id/war-bonds/summon", post(api::summon_bonded_weapon_handler))

        // ── Feats ───────────────────────────────────────────────────────────
        .route("/api/feats", get(api::list_feats_handler))
        .route("/api/campaigns/:id/feats", get(api::get_available_feats_handler))
        .route("/api/campaigns/:id/player-feats", get(api::get_player_feats_handler))

        .layer(cors)
        .with_state(app_state);
    // Only this computer can connect, because the API has no login. Set HOST to
    // 0.0.0.0 to play from another device on your own network.
    let addr = format!("{}:{}", env_or("HOST", "127.0.0.1"), port);
    tracing::info!("MythWeaver backend listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

async fn health_check() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({"status": "ok", "service": "mythweaver-backend"}))
}