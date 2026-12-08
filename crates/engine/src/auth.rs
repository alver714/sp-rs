//! Вход: OAuth PKCE с локальным колбэком, хранение токенов.
//!
//! Два входа:
//! 1. librespot (воспроизведение) — client ID официального клиента, как у librespot.
//! 2. Web API (поиск, библиотека) — client ID приложения пользователя.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use rand::Rng;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sp_proto::{now_ms, paths};

use crate::config::Config;

pub const KEYMASTER_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
pub const REDIRECT_PORT: u16 = 8989;
pub const REDIRECT_URI: &str = "http://127.0.0.1:8989/login";

pub const STREAMING_SCOPES: &[&str] = &[
    "streaming",
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
    "app-remote-control",
    "playlist-read-private",
    "playlist-read-collaborative",
    "user-library-read",
    "user-library-modify",
    "user-read-private",
    "user-personalized",
];

pub const WEB_SCOPES: &[&str] = &[
    "user-library-read",
    "user-library-modify",
    "user-follow-read",
    "user-follow-modify",
    "playlist-read-private",
    "playlist-read-collaborative",
    "playlist-modify-public",
    "playlist-modify-private",
    "user-read-private",
    "user-read-recently-played",
    "user-top-read",
    // устройства и перенос музыки (/devices)
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
];

const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const AUTHORIZE_URL: &str = "https://accounts.spotify.com/authorize";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebToken {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix-время истечения, мс.
    pub expires_at: u64,
}

impl WebToken {
    pub fn path() -> PathBuf {
        paths::config_dir().join("webapi_token.json")
    }

    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(paths::config_dir())?;
        let path = Self::path();
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        restrict(&path);
        Ok(())
    }

    pub fn expires_soon(&self) -> bool {
        self.expires_at <= now_ms() + 60_000
    }
}

/// Права 0600 на файл с секретами.
pub fn restrict(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Кэш librespot: учётные данные в конфиге, громкость и аудио в кэше.
pub fn librespot_cache(cfg: &Config) -> Result<Cache> {
    let audio = (cfg.audio_cache_mb > 0).then(|| paths::cache_dir().join("audio"));
    let limit = (cfg.audio_cache_mb > 0).then_some(cfg.audio_cache_mb * 1024 * 1024);
    Cache::new(
        Some(paths::config_dir()),
        Some(paths::cache_dir()),
        audio,
        limit,
    )
    .map_err(|e| anyhow!("кэш librespot: {e}"))
}

pub fn stored_credentials(cfg: &Config) -> Option<Credentials> {
    librespot_cache(cfg).ok()?.credentials()
}

pub fn credentials_path() -> PathBuf {
    paths::config_dir().join("credentials.json")
}

struct Pkce {
    verifier: String,
    challenge: String,
}

fn pkce() -> Pkce {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::rng();
    let verifier: String = (0..96)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect();
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    Pkce {
        verifier,
        challenge,
    }
}

fn random_state() -> String {
    let mut rng = rand::rng();
    (0..24)
        .map(|_| format!("{:x}", rng.random_range(0..16u8)))
        .collect()
}

/// Полный OAuth PKCE: открывает браузер, ждёт колбэк, меняет код на токен.
pub async fn oauth_flow(client_id: &str, scopes: &[&str]) -> Result<WebToken> {
    let pkce = pkce();
    let state = random_state();
    let url = Url::parse_with_params(
        AUTHORIZE_URL,
        &[
            ("client_id", client_id),
            ("response_type", "code"),
            ("redirect_uri", REDIRECT_URI),
            ("code_challenge_method", "S256"),
            ("code_challenge", pkce.challenge.as_str()),
            ("scope", &scopes.join(" ")),
            ("state", state.as_str()),
        ],
    )?;

    // слушаем порт до открытия браузера, чтобы не пропустить редирект
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
        .with_context(|| format!("порт {REDIRECT_PORT} занят — закрой то, что его держит"))?;

    println!("  Открываю браузер. Если не открылся, перейди по ссылке:\n  {url}\n");
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener)
        .arg(url.as_str())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let expected_state = state.clone();
    let code = tokio::task::spawn_blocking(move || wait_for_code(listener, &expected_state))
        .await
        .map_err(|e| anyhow!("{e}"))??;

    let resp = reqwest::Client::new()
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", client_id),
            ("code_verifier", pkce.verifier.as_str()),
        ])
        .send()
        .await?;
    parse_token_response(client_id, resp, None).await
}

pub async fn refresh(token: &WebToken) -> Result<WebToken> {
    let Some(refresh) = &token.refresh_token else {
        bail!("нет refresh-токена — запусти `sp login`");
    };
    let resp = reqwest::Client::new()
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", token.client_id.as_str()),
        ])
        .send()
        .await?;
    parse_token_response(&token.client_id, resp, Some(refresh.clone())).await
}

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

async fn parse_token_response(
    client_id: &str,
    resp: reqwest::Response,
    old_refresh: Option<String>,
) -> Result<WebToken> {
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        bail!("Spotify отказал в токене ({status}): {body}");
    }
    let t: TokenResp = serde_json::from_str(&body).context("разбор ответа с токеном")?;
    Ok(WebToken {
        client_id: client_id.to_string(),
        access_token: t.access_token,
        // Spotify не всегда присылает новый refresh-токен — оставляем старый
        refresh_token: t.refresh_token.or(old_refresh),
        expires_at: now_ms() + t.expires_in * 1000,
    })
}

/// Принимает соединения, пока не придёт запрос с `code`.
/// Браузер может сначала запросить favicon — такие запросы пропускаем.
fn wait_for_code(listener: TcpListener, expected_state: &str) -> Result<String> {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            continue;
        }
        let target = line.split_whitespace().nth(1).unwrap_or_default();
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
            respond(&mut stream, "400 Bad Request", "");
            continue;
        };
        let get = |k: &str| {
            url.query_pairs()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.into_owned())
        };
        if let Some(err) = get("error") {
            respond(
                &mut stream,
                "200 OK",
                &page("Вход отменён", "Можно закрыть вкладку."),
            );
            bail!("Spotify вернул ошибку: {err}");
        }
        let Some(code) = get("code") else {
            respond(&mut stream, "404 Not Found", "");
            continue;
        };
        if get("state").as_deref() != Some(expected_state) {
            respond(
                &mut stream,
                "400 Bad Request",
                &page("Неверный state", "Попробуй ещё раз."),
            );
            continue;
        }
        respond(
            &mut stream,
            "200 OK",
            &page("Готово ✓", "Возвращайся в терминал."),
        );
        return Ok(code);
    }
    bail!("колбэк-сервер остановился без кода")
}

fn page(title: &str, text: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>sp</title>\
         <body style=\"font:16px -apple-system,sans-serif;background:#111;color:#eee;\
         display:grid;place-items:center;height:100vh;margin:0\">\
         <div style=\"text-align:center\"><h1 style=\"color:#1ed760\">{title}</h1><p>{text}</p></div>"
    )
}

fn respond(stream: &mut std::net::TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_shape() {
        let p = pkce();
        assert_eq!(p.verifier.len(), 96);
        assert_eq!(p.challenge.len(), 43);
        assert!(!p.challenge.contains('='));
    }
}
