mod cli;
mod tui;

use anyhow::Result;
use clap::{Parser, Subcommand};
use sp_proto::Request;

use cli::Oneshot;

/// Терминальный плеер Spotify.
#[derive(Parser)]
#[command(
    name = "sp",
    version,
    about = "Терминальный плеер Spotify",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Войти в Spotify (воспроизведение + Web API)
    Login {
        /// Только Web API (поиск и библиотека)
        #[arg(long)]
        web: bool,
        /// Client ID приложения с developer.spotify.com
        #[arg(long)]
        client_id: Option<String>,
    },
    /// Запустить демон в этом терминале (обычно стартует сам)
    Daemon,
    /// Играть: ссылку Spotify или первый найденный трек; без аргументов — продолжить
    Play {
        query: Vec<String>,
    },
    Pause,
    Resume,
    /// Пауза/продолжить
    Toggle,
    Next,
    Prev,
    /// Перемотка: 1:23, 83, +10, -10
    Seek {
        #[arg(allow_hyphen_values = true)]
        pos: String,
    },
    /// Громкость: 60, +5, -5; без аргумента — показать
    Vol {
        #[arg(allow_hyphen_values = true)]
        level: Option<String>,
    },
    /// Лайк текущего трека (повторно — снять)
    Like,
    Shuffle,
    Repeat,
    /// Что играет
    Status {
        #[arg(long)]
        json: bool,
    },
    Search {
        query: Vec<String>,
    },
    Queue,
    /// Устройства Spotify Connect
    Devices,
    /// Выключить музыку и демон
    Stop,
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("sp: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let Some(cmd) = cli.cmd else {
        let (client, events) = cli::connect_or_spawn().await?;
        return tui::run(client, events).await;
    };
    match cmd {
        Cmd::Login { web, client_id } => {
            cli::login(web, client_id).await?;
            if let Ok((c, _)) = cli::connect().await {
                let _ = c.request(Request::Reload).await;
            }
            println!("  Готово. Запусти \x1b[1msp\x1b[0m");
            Ok(())
        }
        Cmd::Daemon => {
            init_logging();
            sp_engine::run_daemon().await
        }
        Cmd::Play { query } => cli::oneshot(Oneshot::Play(query)).await,
        Cmd::Pause => cli::oneshot(Oneshot::Simple(Request::Pause)).await,
        Cmd::Resume => cli::oneshot(Oneshot::Simple(Request::Resume)).await,
        Cmd::Toggle => cli::oneshot(Oneshot::Simple(Request::Toggle)).await,
        Cmd::Next => cli::oneshot(Oneshot::Simple(Request::Next)).await,
        Cmd::Prev => cli::oneshot(Oneshot::Simple(Request::Prev)).await,
        Cmd::Seek { pos } => cli::oneshot(Oneshot::Seek(pos)).await,
        Cmd::Vol { level } => cli::oneshot(Oneshot::Vol(level)).await,
        Cmd::Like => {
            cli::oneshot(Oneshot::Simple(Request::Like {
                uri: None,
                on: None,
            }))
            .await
        }
        Cmd::Shuffle => cli::oneshot(Oneshot::Simple(Request::Shuffle { on: None })).await,
        Cmd::Repeat => cli::oneshot(Oneshot::Simple(Request::Repeat { mode: None })).await,
        Cmd::Status { json } => cli::oneshot(Oneshot::Status(json)).await,
        Cmd::Search { query } => cli::oneshot(Oneshot::Search(query)).await,
        Cmd::Queue => cli::oneshot(Oneshot::Queue).await,
        Cmd::Devices => cli::oneshot(Oneshot::Devices).await,
        Cmd::Stop => cli::oneshot(Oneshot::Stop).await,
    }
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("SP_LOG").unwrap_or_else(|_| {
        EnvFilter::new("info,librespot=warn,librespot_playback=warn,symphonia=warn")
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}
