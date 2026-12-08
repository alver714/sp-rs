//! Движок sp: librespot + очередь + Web API + IPC-сервер.

pub mod auth;
pub mod config;
pub mod engine;
pub mod eq;
pub mod lyrics;
pub mod meta;
pub mod queue;
pub mod server;
pub mod spectrum;
pub mod vocal;
pub mod webapi;

use anyhow::{Context, Result};
use librespot_core::authentication::Credentials;
use librespot_core::{Session, SessionConfig};
use sp_proto::paths;
use tracing::info;

pub use config::Config;
pub use engine::Engine;

/// Запускает демон и ждёт команды на выход (Shutdown, SIGINT, SIGTERM).
pub async fn run_daemon() -> Result<()> {
    std::fs::create_dir_all(paths::cache_dir())?;
    let cfg = Config::load()?;
    let listener = server::bind(&paths::socket_path()).await?;
    info!("демон слушает {}", paths::socket_path().display());

    let engine = Engine::new(cfg)?;
    engine.start();
    tokio::spawn(server::serve(engine.clone(), listener));

    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    // SIGHUP при закрытии терминала не должен убивать музыку
    let mut hup = signal(SignalKind::hangup())?;
    tokio::spawn(async move { while hup.recv().await.is_some() {} });

    tokio::select! {
        _ = engine.shutdown.notified() => info!("выход по команде"),
        _ = term.recv() => info!("SIGTERM"),
        _ = int.recv() => info!("SIGINT"),
    }
    engine.stop_playback();
    let _ = std::fs::remove_file(paths::socket_path());
    // даём плееру мгновение остановить звук
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    Ok(())
}

/// Шаг 1 входа: OAuth для librespot, сохраняет переиспользуемые учётные данные.
pub async fn login_streaming(cfg: &Config) -> Result<String> {
    let token = auth::oauth_flow(auth::KEYMASTER_CLIENT_ID, auth::STREAMING_SCOPES).await?;
    let cache = auth::librespot_cache(cfg)?;
    let session = Session::new(SessionConfig::default(), Some(cache));
    session
        .connect(Credentials::with_access_token(token.access_token), true)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
        .context("подключение к Spotify")?;
    auth::restrict(&auth::credentials_path());
    let user = session.username();
    session.shutdown();
    Ok(user)
}

/// Шаг 2 входа: OAuth для Web API с Client ID пользователя.
pub async fn login_web(client_id: &str) -> Result<()> {
    let token = auth::oauth_flow(client_id, auth::WEB_SCOPES).await?;
    token.save()?;
    Ok(())
}
