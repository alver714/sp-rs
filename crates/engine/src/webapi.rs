//! Тонкий клиент Spotify Web API — только то, что недоступно через librespot:
//! поиск, Liked Songs, список плейлистов, альбомы, лайки.
//!
//! С февраля 2026 в Development Mode: поиск максимум 10 результатов на тип,
//! содержимое чужих плейлистов не отдаётся (его берём через librespot),
//! лайки — через `/me/library` с URI.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sp_proto::{Collection, CollectionKind, SearchResults, Track};
use tokio::sync::Mutex;

use crate::auth::{self, WebToken};

const API: &str = "https://api.spotify.com/v1";

pub struct WebApi {
    http: reqwest::Client,
    token: Mutex<WebToken>,
}

impl WebApi {
    pub fn new(token: WebToken) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http client");
        Self {
            http,
            token: Mutex::new(token),
        }
    }

    async fn bearer(&self, force_refresh: bool) -> Result<String> {
        let mut tok = self.token.lock().await;
        if force_refresh || tok.expires_soon() {
            let fresh = auth::refresh(&tok).await?;
            fresh.save()?;
            *tok = fresh;
        }
        Ok(tok.access_token.clone())
    }

    async fn call(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
    ) -> Result<reqwest::Response> {
        self.call_with(method, url, query, None).await
    }

    async fn call_with(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<reqwest::Response> {
        let mut refreshed = false;
        let mut throttled = false;
        loop {
            let bearer = self.bearer(false).await?;
            let mut req = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&bearer)
                .query(query);
            req = match body {
                Some(b) => req.json(b),
                None => req.header("content-length", "0"),
            };
            let resp = req.send().await?;
            match resp.status() {
                StatusCode::UNAUTHORIZED if !refreshed => {
                    refreshed = true;
                    self.bearer(true).await?;
                }
                StatusCode::TOO_MANY_REQUESTS if !throttled => {
                    throttled = true;
                    let wait = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(1)
                        .min(5);
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                s if s.is_success() => return Ok(resp),
                s => {
                    let body = resp.text().await.unwrap_or_default();
                    let msg = serde_json::from_str::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| v["error"]["message"].as_str().map(String::from))
                        .unwrap_or(body);
                    let lower = msg.to_lowercase();
                    if matches!(s, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
                        && (lower.contains("scope") || lower.contains("permission"))
                    {
                        bail!("у входа нет прав на это действие — войди заново: sp login --web");
                    }
                    if s == StatusCode::NOT_FOUND && lower.contains("device") {
                        bail!(
                            "устройство не найдено — возможно, оно уснуло; открой на нём Spotify"
                        );
                    }
                    bail!("Web API {s}: {msg}");
                }
            }
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{API}{path}")
        };
        let resp = self.call(Method::GET, &url, query).await?;
        let body = resp.text().await?;
        serde_json::from_str(&body).map_err(|e| anyhow!("разбор ответа {path}: {e}"))
    }

    pub async fn me(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Me {
            id: String,
            display_name: Option<String>,
        }
        let me: Me = self.get("/me", &[]).await?;
        Ok(me.display_name.unwrap_or(me.id))
    }

    pub async fn search(&self, q: &str) -> Result<SearchResults> {
        #[derive(Deserialize)]
        struct Page<T> {
            #[serde(default = "Vec::new")]
            items: Vec<Option<T>>,
        }
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            tracks: Option<Page<ApiTrack>>,
            #[serde(default)]
            albums: Option<Page<ApiAlbum>>,
            #[serde(default)]
            artists: Option<Page<ApiArtist>>,
            #[serde(default)]
            playlists: Option<Page<ApiPlaylist>>,
        }
        let r: Resp = self
            .get(
                "/search",
                &[
                    ("q", q.to_string()),
                    ("type", "track,album,artist,playlist".into()),
                    ("limit", "10".into()),
                ],
            )
            .await?;
        fn flat<T>(p: Option<Page<T>>) -> impl Iterator<Item = T> {
            p.map(|p| p.items).unwrap_or_default().into_iter().flatten()
        }
        Ok(SearchResults {
            tracks: flat(r.tracks).filter_map(ApiTrack::into_track).collect(),
            albums: flat(r.albums).map(ApiAlbum::into_collection).collect(),
            artists: flat(r.artists).map(ApiArtist::into_collection).collect(),
            playlists: flat(r.playlists)
                .map(ApiPlaylist::into_collection)
                .collect(),
        })
    }

    /// Все Liked Songs.
    pub async fn liked(&self) -> Result<Vec<Track>> {
        #[derive(Deserialize)]
        struct Saved {
            track: Option<ApiTrack>,
        }
        #[derive(Deserialize)]
        struct Page {
            items: Vec<Saved>,
            total: u32,
        }
        let first: Page = self
            .get(
                "/me/tracks",
                &[("limit", "50".into()), ("offset", "0".into())],
            )
            .await?;
        let total = first.total;
        let mut out: Vec<Track> = first
            .items
            .into_iter()
            .filter_map(|s| s.track?.into_track())
            .collect();
        // остальные страницы параллельно, порциями
        let offsets: Vec<u32> = (50..total).step_by(50).collect();
        for chunk in offsets.chunks(6) {
            let futs = chunk.iter().map(|&off| async move {
                self.get::<Page>(
                    "/me/tracks",
                    &[("limit", "50".into()), ("offset", off.to_string())],
                )
                .await
            });
            for page in futures::future::join_all(futs).await {
                out.extend(
                    page?
                        .items
                        .into_iter()
                        .filter_map(|s| s.track?.into_track()),
                );
            }
        }
        Ok(out)
    }

    pub async fn playlists(&self) -> Result<Vec<Collection>> {
        #[derive(Deserialize)]
        struct Page {
            items: Vec<Option<ApiPlaylist>>,
            next: Option<String>,
        }
        let mut out = Vec::new();
        let mut page: Page = self.get("/me/playlists", &[("limit", "50".into())]).await?;
        loop {
            out.extend(
                page.items
                    .into_iter()
                    .flatten()
                    .map(ApiPlaylist::into_collection),
            );
            match page.next {
                Some(next) if out.len() < 2000 => page = self.get(&next, &[]).await?,
                _ => break,
            }
        }
        Ok(out)
    }

    pub async fn album(&self, id: &str) -> Result<(String, Vec<Track>)> {
        #[derive(Deserialize)]
        struct TrackPage {
            items: Vec<ApiTrack>,
            next: Option<String>,
        }
        #[derive(Deserialize)]
        struct Full {
            uri: String,
            name: String,
            #[serde(default)]
            images: Vec<ApiImage>,
            tracks: TrackPage,
        }
        let full: Full = self.get(&format!("/albums/{id}"), &[]).await?;
        let album = ApiAlbumRef {
            uri: Some(full.uri.clone()),
            name: full.name.clone(),
            images: full.images,
        };
        let mut items = full.tracks.items;
        let mut next = full.tracks.next;
        while let Some(url) = next {
            let p: TrackPage = self.get(&url, &[]).await?;
            items.extend(p.items);
            next = p.next;
        }
        let tracks = items
            .into_iter()
            .filter_map(|mut t| {
                t.album = Some(album.clone());
                t.into_track()
            })
            .collect();
        Ok((full.name, tracks))
    }

    pub async fn devices(&self) -> Result<Vec<sp_proto::Device>> {
        #[derive(Deserialize)]
        struct D {
            id: Option<String>,
            name: String,
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            is_active: bool,
            #[serde(default)]
            is_restricted: bool,
            #[serde(default)]
            volume_percent: Option<u8>,
        }
        #[derive(Deserialize)]
        struct Resp {
            devices: Vec<D>,
        }
        let r: Resp = self.get("/me/player/devices", &[]).await?;
        Ok(r.devices
            .into_iter()
            .filter_map(|d| {
                Some(sp_proto::Device {
                    id: d.id?,
                    name: d.name,
                    kind: d.kind,
                    active: d.is_active,
                    volume: d.volume_percent,
                    this: false,
                    restricted: d.is_restricted,
                })
            })
            .collect())
    }

    /// Переносит текущее воспроизведение аккаунта на устройство.
    pub async fn transfer(&self, device_id: &str, play: bool) -> Result<()> {
        let body = serde_json::json!({ "device_ids": [device_id], "play": play });
        self.call_with(Method::PUT, &format!("{API}/me/player"), &[], Some(&body))
            .await?;
        Ok(())
    }

    /// Запускает список треков на устройстве с позиции `position_ms` первого трека.
    pub async fn play_on(&self, device_id: &str, uris: &[String], position_ms: u32) -> Result<()> {
        let body = serde_json::json!({ "uris": uris, "position_ms": position_ms });
        self.call_with(
            Method::PUT,
            &format!("{API}/me/player/play"),
            &[("device_id", device_id.to_string())],
            Some(&body),
        )
        .await?;
        Ok(())
    }

    pub async fn set_saved(&self, uri: &str, saved: bool) -> Result<()> {
        let method = if saved { Method::PUT } else { Method::DELETE };
        self.call(
            method,
            &format!("{API}/me/library"),
            &[("uris", uri.to_string())],
        )
        .await?;
        Ok(())
    }

    pub async fn is_saved(&self, uri: &str) -> Result<bool> {
        let v: Vec<bool> = self
            .get("/me/library/contains", &[("uris", uri.to_string())])
            .await?;
        Ok(v.first().copied().unwrap_or(false))
    }
}

#[derive(Deserialize, Clone)]
struct ApiImage {
    url: String,
    #[serde(default)]
    width: Option<u32>,
}

/// (большая ~300px, маленькая ~64px)
fn pick_images(images: &[ApiImage]) -> (Option<String>, Option<String>) {
    if images.is_empty() {
        return (None, None);
    }
    let mut sorted: Vec<&ApiImage> = images.iter().collect();
    sorted.sort_by_key(|i| i.width.unwrap_or(0));
    let small = sorted.first().map(|i| i.url.clone());
    let big = sorted
        .iter()
        .find(|i| i.width.unwrap_or(0) >= 250)
        .or(sorted.last())
        .map(|i| i.url.clone());
    (big, small)
}

#[derive(Deserialize)]
struct ApiArtistRef {
    name: String,
}

#[derive(Deserialize, Clone)]
struct ApiAlbumRef {
    #[serde(default)]
    uri: Option<String>,
    name: String,
    #[serde(default)]
    images: Vec<ApiImage>,
}

#[derive(Deserialize)]
struct ApiTrack {
    #[serde(default)]
    uri: Option<String>,
    name: String,
    duration_ms: u32,
    #[serde(default)]
    artists: Vec<ApiArtistRef>,
    #[serde(default)]
    album: Option<ApiAlbumRef>,
    #[serde(default)]
    is_local: bool,
}

impl ApiTrack {
    fn into_track(self) -> Option<Track> {
        let uri = self.uri.filter(|u| u.starts_with("spotify:track:"))?;
        if self.is_local {
            return None;
        }
        let (cover, cover_small) = self
            .album
            .as_ref()
            .map(|a| pick_images(&a.images))
            .unwrap_or_default();
        Some(Track {
            uri,
            name: self.name,
            artists: self.artists.into_iter().map(|a| a.name).collect(),
            album: self
                .album
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_default(),
            album_uri: self.album.and_then(|a| a.uri),
            duration_ms: self.duration_ms,
            cover,
            cover_small,
        })
    }
}

#[derive(Deserialize)]
struct ApiAlbum {
    uri: String,
    name: String,
    #[serde(default)]
    artists: Vec<ApiArtistRef>,
    #[serde(default)]
    images: Vec<ApiImage>,
    #[serde(default)]
    total_tracks: Option<u32>,
    #[serde(default)]
    release_date: Option<String>,
}

impl ApiAlbum {
    fn into_collection(self) -> Collection {
        let artists = self
            .artists
            .into_iter()
            .map(|a| a.name)
            .collect::<Vec<_>>()
            .join(", ");
        let year = self
            .release_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .unwrap_or("");
        let subtitle = if year.is_empty() {
            artists
        } else {
            format!("{artists} · {year}")
        };
        Collection {
            uri: self.uri,
            kind: CollectionKind::Album,
            name: self.name,
            subtitle,
            cover: pick_images(&self.images).1,
            total: self.total_tracks,
        }
    }
}

#[derive(Deserialize)]
struct ApiArtist {
    uri: String,
    name: String,
    #[serde(default)]
    images: Vec<ApiImage>,
    #[serde(default)]
    genres: Vec<String>,
}

impl ApiArtist {
    fn into_collection(self) -> Collection {
        Collection {
            uri: self.uri,
            kind: CollectionKind::Artist,
            name: self.name,
            subtitle: self
                .genres
                .into_iter()
                .take(2)
                .collect::<Vec<_>>()
                .join(", "),
            cover: pick_images(&self.images).1,
            total: None,
        }
    }
}

#[derive(Deserialize)]
struct ApiTotal {
    #[serde(default)]
    total: Option<u32>,
}

#[derive(Deserialize)]
struct ApiOwner {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct ApiPlaylist {
    uri: String,
    name: String,
    #[serde(default)]
    owner: Option<ApiOwner>,
    #[serde(default)]
    images: Option<Vec<ApiImage>>,
    /// С февраля 2026 поле называется `items`, раньше — `tracks`.
    #[serde(default, alias = "tracks")]
    items: Option<ApiTotal>,
}

impl ApiPlaylist {
    fn into_collection(self) -> Collection {
        let owner = self
            .owner
            .and_then(|o| o.display_name.or(o.id))
            .unwrap_or_default();
        Collection {
            uri: self.uri,
            kind: CollectionKind::Playlist,
            name: self.name,
            subtitle: owner,
            cover: pick_images(self.images.as_deref().unwrap_or_default()).1,
            total: self.items.and_then(|t| t.total),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_playlist_shape_and_null_items() {
        let json = r#"{"items":[null,{"uri":"spotify:playlist:1","name":"Mix","owner":{"display_name":"me"},
            "images":null,"items":{"total":12}}]}"#;
        #[derive(Deserialize)]
        struct P {
            items: Vec<Option<ApiPlaylist>>,
        }
        let p: P = serde_json::from_str(json).unwrap();
        let c: Vec<Collection> = p
            .items
            .into_iter()
            .flatten()
            .map(ApiPlaylist::into_collection)
            .collect();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].total, Some(12));
        assert_eq!(c[0].subtitle, "me");
    }

    #[test]
    fn picks_images() {
        let imgs = vec![
            ApiImage {
                url: "640".into(),
                width: Some(640),
            },
            ApiImage {
                url: "300".into(),
                width: Some(300),
            },
            ApiImage {
                url: "64".into(),
                width: Some(64),
            },
        ];
        assert_eq!(pick_images(&imgs), (Some("300".into()), Some("64".into())));
    }
}
