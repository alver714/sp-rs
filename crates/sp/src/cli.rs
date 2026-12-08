//! Команды без интерфейса и запуск демона.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use sp_engine::Config;
use sp_proto::client::Client;
use sp_proto::{Event, PlayerState, Repeat, Request, Response, fmt_time, normalize_uri, paths};
use tokio::sync::mpsc::UnboundedReceiver;

pub async fn connect() -> Result<(Client, UnboundedReceiver<Event>)> {
    Client::connect(&paths::socket_path()).await
}

/// Подключается к демону, при необходимости запуская его в фоне.
pub async fn connect_or_spawn() -> Result<(Client, UnboundedReceiver<Event>)> {
    if let Ok(c) = connect().await {
        return Ok(c);
    }
    spawn_daemon()?;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(c) = connect().await {
            return Ok(c);
        }
    }
    bail!(
        "демон не запустился — смотри лог {}",
        paths::log_path().display()
    )
}

fn spawn_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(paths::cache_dir())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths::log_path())?;
    Command::new(exe)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .context("запуск демона")?;
    Ok(())
}

async fn read_line() -> Result<String> {
    tokio::task::spawn_blocking(|| {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok::<_, std::io::Error>(s.trim().to_string())
    })
    .await?
    .map_err(Into::into)
}

/// Интерактивный вход: librespot и (по желанию) Web API.
pub async fn login(web_only: bool, client_id: Option<String>) -> Result<()> {
    let mut cfg = Config::load()?;
    println!();
    println!("  \x1b[1;32m♫ sp\x1b[0m · вход в Spotify\n");

    if !web_only {
        println!("  \x1b[1mШаг 1/2 · воспроизведение\x1b[0m");
        let user = sp_engine::login_streaming(&cfg).await?;
        println!("  \x1b[32m✓\x1b[0m вошёл как {user}\n");
    }

    println!("  \x1b[1mШаг 2/2 · поиск и библиотека (Web API)\x1b[0m");
    let id = match client_id.or(cfg.client_id.clone()) {
        Some(id) => {
            println!("  Client ID: {id}");
            id
        }
        None => {
            println!("  Spotify даёт доступ к Web API только через твоё приложение разработчика:");
            println!(
                "    1. открой \x1b[4mhttps://developer.spotify.com/dashboard\x1b[0m → Create app"
            );
            println!(
                "    2. Redirect URI: \x1b[1m{}\x1b[0m, API: Web API",
                sp_engine::auth::REDIRECT_URI
            );
            println!("    3. скопируй Client ID из настроек приложения");
            print!("  Client ID (Enter — пропустить): ");
            std::io::stdout().flush()?;
            let id = read_line().await?;
            if id.is_empty() {
                println!(
                    "  пропущено — поиск и библиотека будут недоступны, ссылки играть можно\n"
                );
                return Ok(());
            }
            id
        }
    };
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("Client ID — это 32 шестнадцатеричных символа, а получено «{id}»");
    }
    // сохраняем заранее: если вход сорвётся, `sp login --web` не спросит ID снова
    cfg.client_id = Some(id.clone());
    cfg.save()?;
    println!(
        "  Если Spotify напишет «redirect_uri: Not matching configuration», открой приложение\n  \
         на developer.spotify.com → Settings → Edit, добавь Redirect URI\n  \
         \x1b[1m{}\x1b[0m ровно так (http, 127.0.0.1, без слеша в конце), нажми Add и Save,\n  \
         затем Ctrl+C здесь и снова \x1b[1msp login --web\x1b[0m\n",
        sp_engine::auth::REDIRECT_URI
    );
    sp_engine::login_web(&id).await?;
    println!("  \x1b[32m✓\x1b[0m Web API подключён\n");
    Ok(())
}

/// Ищет и играет первый найденный трек.
pub async fn play_query(c: &Client, q: &str) -> Result<String> {
    let Response::Search(res) = c
        .request(Request::Search {
            query: q.to_string(),
        })
        .await?
    else {
        bail!("неожиданный ответ демона");
    };
    let t = res
        .tracks
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("ничего не нашлось: {q}"))?;
    let label = format!("{} — {}", t.name, t.artists_joined());
    c.request(Request::PlayTracks {
        tracks: vec![t],
        index: 0,
        context: None,
    })
    .await?;
    Ok(label)
}

fn status_text(st: &PlayerState) -> String {
    let Some(t) = &st.track else {
        return "ничего не играет".into();
    };
    let icon = if st.playing { "▶" } else { "❚❚" };
    let mut s = format!(
        "{icon} {} — {}  {} / {}",
        t.name,
        t.artists_joined(),
        fmt_time(st.position_now()),
        fmt_time(t.duration_ms)
    );
    if !t.album.is_empty() {
        s.push_str(&format!("  · {}", t.album));
    }
    s
}

fn parse_seek(s: &str, st: &PlayerState) -> Result<Request> {
    let dur = st.track.as_ref().map_or(0, |t| t.duration_ms);
    if dur == 0 {
        bail!("ничего не играет");
    }
    let ms = crate::tui::parse_seek_arg(s, st.position_now(), dur)
        .ok_or_else(|| anyhow!("формат: 1:23, 83, +30, -10 или 50%"))?;
    Ok(Request::Seek { ms })
}

pub enum Oneshot {
    Play(Vec<String>),
    Simple(Request),
    Seek(String),
    Vol(Option<String>),
    Status(bool),
    Search(Vec<String>),
    Queue,
    Devices,
    Stop,
}

pub async fn oneshot(cmd: Oneshot) -> Result<()> {
    if let Oneshot::Stop = cmd {
        match connect().await {
            Ok((c, _)) => {
                c.request(Request::Shutdown).await?;
                println!("демон остановлен");
            }
            Err(_) => println!("демон не запущен"),
        }
        return Ok(());
    }
    let (c, _events) = connect_or_spawn().await?;
    let state = || async {
        match c.request(Request::Status).await? {
            Response::State(s) => Ok::<_, anyhow::Error>(*s),
            _ => bail!("неожиданный ответ"),
        }
    };
    match cmd {
        Oneshot::Play(words) => {
            let q = words.join(" ");
            if q.trim().is_empty() {
                c.request(Request::Resume).await?;
            } else if let Some(uri) = normalize_uri(&q) {
                c.request(Request::Play { uri }).await?;
            } else {
                println!("▶ {}", play_query(&c, &q).await?);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            println!("{}", status_text(&state().await?));
        }
        Oneshot::Simple(req) => {
            let show = matches!(req, Request::Next | Request::Prev);
            match c.request(req).await? {
                Response::Liked(v) => println!(
                    "{}",
                    if v {
                        "♥ в любимых"
                    } else {
                        "♡ убрано из любимых"
                    }
                ),
                _ if show => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    println!("{}", status_text(&state().await?));
                }
                _ => {}
            }
        }
        Oneshot::Seek(s) => {
            let st = state().await?;
            c.request(parse_seek(&s, &st)?).await?;
        }
        Oneshot::Vol(None) => println!("громкость {}%", state().await?.volume),
        Oneshot::Vol(Some(v)) => {
            let n: i16 = v
                .trim_end_matches('%')
                .parse()
                .context("громкость — число 0–100")?;
            if v.starts_with('+') || v.starts_with('-') {
                c.request(Request::VolumeBy { delta: n }).await?;
            } else {
                c.request(Request::Volume {
                    level: n.clamp(0, 100) as u8,
                })
                .await?;
            }
            println!("громкость {}%", state().await?.volume);
        }
        Oneshot::Status(json) => {
            let st = state().await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                println!("{}", status_text(&st));
                let repeat = match st.repeat {
                    Repeat::Off => "",
                    Repeat::All => " · повтор",
                    Repeat::One => " · повтор трека",
                };
                if st.track.is_some() {
                    println!(
                        "громкость {}%{}{} · в очереди {}",
                        st.volume,
                        if st.shuffle {
                            " · перемешивание"
                        } else {
                            ""
                        },
                        repeat,
                        st.up_next_total
                    );
                }
            }
        }
        Oneshot::Search(words) => {
            let q = words.join(" ");
            let Response::Search(res) = c.request(Request::Search { query: q }).await? else {
                bail!("неожиданный ответ");
            };
            for t in &res.tracks {
                println!(
                    "{:<40} {:<28} {}",
                    trunc(&t.name, 40),
                    trunc(&t.artists_joined(), 28),
                    t.uri
                );
            }
            for a in &res.albums {
                println!(
                    "альбом   {:<40} {:<28} {}",
                    trunc(&a.name, 40),
                    trunc(&a.subtitle, 28),
                    a.uri
                );
            }
        }
        Oneshot::Queue => {
            let st = state().await?;
            println!("{}", status_text(&st));
            for (i, t) in st.up_next.iter().enumerate() {
                println!("{:>3}. {} — {}", i + 1, t.name, t.artists_joined());
            }
            if st.up_next_total > st.up_next.len() {
                println!("     … ещё {}", st.up_next_total - st.up_next.len());
            }
        }
        Oneshot::Devices => {
            let Response::Devices(list) = c.request(Request::Devices).await? else {
                bail!("неожиданный ответ");
            };
            if list.is_empty() {
                println!("устройств не видно — открой Spotify на телефоне, колонке или ТВ");
            }
            for d in list {
                let mut tags = vec![];
                if d.active {
                    tags.push("▶ играет");
                }
                if d.this {
                    tags.push("это sp");
                }
                if d.restricted {
                    tags.push("без управления");
                }
                let vol = d.volume.map(|v| format!("{v}%")).unwrap_or_default();
                println!(
                    "{:<12} {:<32} {:>4}  {}",
                    d.kind,
                    trunc(&d.name, 32),
                    vol,
                    tags.join(", ")
                );
            }
        }
        Oneshot::Stop => unreachable!(),
    }
    Ok(())
}

fn trunc(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}
