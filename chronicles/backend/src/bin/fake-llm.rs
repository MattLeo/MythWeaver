//! `cargo run --bin fake-llm`, then start the game with
//! ANTHROPIC_BASE_URL=http://127.0.0.1:3999 and any ANTHROPIC_API_KEY.

#[allow(dead_code)]
#[path = "../fake_llm.rs"]
mod fake_llm;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::var("FAKE_LLM_PORT").unwrap_or_else(|_| "3999".into());
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await?;
    println!("Fake storyteller ready. Start the game with ANTHROPIC_BASE_URL=http://{}", listener.local_addr()?);
    axum::serve(listener, fake_llm::router(Default::default())).await?;
    Ok(())
}
