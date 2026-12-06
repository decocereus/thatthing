use anyhow::Result;
use engram_server::{build_router, build_state_from_env};
use std::net::SocketAddr;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "engram_server=info,tower_http=info".into()),
        )
        .init();

    let bind = std::env::var("ENGRAM_SERVER_BIND").unwrap_or_else(|_| "127.0.0.1:47890".into());
    let addr: SocketAddr = bind.parse()?;
    let public_base_url = std::env::var("ENGRAM_PUBLIC_URL")
        .unwrap_or_else(|_| format!("http://{}", addr));
    let data_dir = std::env::var("ENGRAM_SERVER_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".engram-server-data"));

    let state = build_state_from_env(data_dir, public_base_url).await?;
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Engram sync server listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}
