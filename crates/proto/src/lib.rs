//! Протокол между демоном `sp` и его клиентами (TUI, CLI, позже GUI).
//!
//! Транспорт: Unix-сокет, по одному JSON-сообщению на строку.
//! Клиент шлёт [`ClientMsg`], демон отвечает [`ServerMsg::Reply`] с тем же `id`
//! и, если клиент подписался, присылает [`ServerMsg::Event`].

pub mod client;
pub mod paths;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Track {
    pub uri: String,
    pub name: String,
    pub artists: Vec<String>,
    pub album: String,
    #[serde(default)]
    pub album_uri: Option<String>,
    pub duration_ms: u32,
    /// URL обложки (~300px).
    #[serde(default)]
    pub cover: Option<String>,
    /// URL маленькой обложки (~64px), удобно для терминала.
    #[serde(default)]
    pub cover_small: Option<String>,
}

impl Track {
    pub fn artists_joined(&self) -> String {
        self.artists.join(", ")
    }

    pub fn id(&self) -> &str {
        self.uri.rsplit(':').next().unwrap_or(&self.uri)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CollectionKind {
    Album,
    Playlist,
    Artist,
    Liked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Collection {
    pub uri: String,
    pub kind: CollectionKind,
    pub name: String,
    /// Артист альбома, владелец плейлиста и т.п.
    pub subtitle: String,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub total: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub albums: Vec<Collection>,
    pub artists: Vec<Collection>,
    pub playlists: Vec<Collection>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Conn {
    #[default]
    Connecting,
    Online,
    /// Нет сохранённого входа — нужен `sp login`.
    NeedLogin,
    Error(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerState {
    pub conn: Conn,
    pub user: Option<String>,
    /// Есть ли доступ к Web API (поиск, библиотека).
    pub web_api: bool,
    pub track: Option<Track>,
    pub playing: bool,
    pub loading: bool,
    pub position_ms: u32,
    /// Unix-время (мс), когда была зафиксирована `position_ms`.
    /// Клиент сам досчитывает позицию, пока `playing`.
    pub position_at: u64,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub liked: Option<bool>,
    pub context: Option<String>,
    /// Ближайшие треки: сначала ручная очередь, потом контекст.
    pub up_next: Vec<Track>,
    pub up_next_total: usize,
    /// Эквалайзер.
    #[serde(default)]
    pub eq: EqInfo,
    /// Сколько голоса убрано для караоке, 0..=100 (0 — оригинал).
    #[serde(default)]
    pub vocal_cut: u8,
    /// Управление перехвачено Spotify Connect: имя устройства-пульта (например, телефона).
    #[serde(default)]
    pub remote: Option<String>,
    /// Имя, под которым демон виден в Spotify Connect (если Connect включён).
    #[serde(default)]
    pub device_name: Option<String>,
}

/// Устройство Spotify Connect (телефон, колонка, компьютер…).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Тип из Web API: Computer, Smartphone, Speaker, TV…
    pub kind: String,
    /// Сейчас играет на нём.
    pub active: bool,
    pub volume: Option<u8>,
    /// Это сам демон sp.
    pub this: bool,
    /// Управлять через Web API нельзя.
    pub restricted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EqInfo {
    /// Имя пресета или «своё».
    pub name: String,
    /// Усиление полос в дБ, по порядку `EQ_BANDS_HZ`.
    pub gains: Vec<f32>,
}

/// Центральные частоты полос эквалайзера.
pub const EQ_BANDS_HZ: [u32; 5] = [60, 250, 1000, 4000, 12000];

impl PlayerState {
    /// Текущая позиция с учётом прошедшего времени.
    pub fn position_now(&self) -> u32 {
        let mut pos = self.position_ms as u64;
        if self.playing && !self.loading {
            pos += now_ms().saturating_sub(self.position_at);
        }
        if let Some(t) = &self.track {
            pos = pos.min(t.duration_ms as u64);
        }
        pos as u32
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricLine {
    pub ms: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lyrics {
    pub track_uri: String,
    /// Пусто, если есть только несинхронизированный текст.
    pub synced: Vec<LyricLine>,
    pub plain: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// Подписаться на события. `spectrum` — присылать полосы спектра,
    /// `wave` — форму волны (для осциллографа).
    Subscribe {
        spectrum: bool,
        #[serde(default)]
        wave: bool,
    },
    /// Играть URI: трек, альбом, плейлист, артист.
    Play {
        uri: String,
    },
    /// Играть список треков начиная с `index`.
    PlayTracks {
        tracks: Vec<Track>,
        index: usize,
        context: Option<String>,
    },
    Enqueue {
        tracks: Vec<Track>,
    },
    EnqueueUri {
        uri: String,
    },
    /// Перейти к `index` в списке `up_next`.
    JumpTo {
        index: usize,
    },
    ClearQueue,
    Toggle,
    Pause,
    Resume,
    Next,
    Prev,
    Seek {
        ms: u32,
    },
    SeekBy {
        delta_ms: i64,
    },
    Volume {
        level: u8,
    },
    VolumeBy {
        delta: i16,
    },
    Shuffle {
        on: Option<bool>,
    },
    Repeat {
        mode: Option<Repeat>,
    },
    /// Лайк/анлайк текущего трека (или `uri`). `on: None` — переключить.
    Like {
        uri: Option<String>,
        on: Option<bool>,
    },
    Search {
        query: String,
    },
    Liked,
    Playlists,
    /// Содержимое альбома/плейлиста/артиста (топ-треки).
    Tracks {
        uri: String,
    },
    Lyrics,
    /// Перечитать вход с диска (после `sp login`).
    /// Эквалайзер: пресет по имени или свои усиления (дБ). Без аргументов — ничего не менять.
    /// Караоке: убрать голос. `cut` — сколько убрать, 0..=100.
    Vocals {
        cut: u8,
    },
    Eq {
        #[serde(default)]
        preset: Option<String>,
        #[serde(default)]
        gains: Option<Vec<f32>>,
    },
    /// Устройства Spotify Connect.
    Devices,
    /// Перенести музыку на устройство.
    Transfer {
        device_id: String,
    },
    Reload,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Ok,
    State(Box<PlayerState>),
    Search(SearchResults),
    Tracks { title: String, tracks: Vec<Track> },
    Collections(Vec<Collection>),
    Lyrics(Option<Lyrics>),
    Devices(Vec<Device>),
    Liked(bool),
    Error(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Event {
    State(Box<PlayerState>),
    /// Полосы спектра 0..=255.
    Spectrum(Vec<u8>),
    /// Форма волны: последние сэмплы, −127..=127.
    Wave(Vec<i8>),
    /// Начал играть новый трек (для лога в истории).
    TrackStarted(Track),
    Notice {
        level: NoticeLevel,
        text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientMsg {
    pub id: u64,
    #[serde(flatten)]
    pub req: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMsg {
    Reply { id: u64, resp: Response },
    Event { ev: Event },
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Нормализует ссылку `open.spotify.com/...` или `spotify:...` в URI.
pub fn normalize_uri(input: &str) -> Option<String> {
    let s = input.trim();
    if let Some(rest) = s.strip_prefix("spotify:") {
        return Some(format!("spotify:{rest}"));
    }
    let rest = s
        .strip_prefix("https://open.spotify.com/")
        .or_else(|| s.strip_prefix("http://open.spotify.com/"))
        .or_else(|| s.strip_prefix("open.spotify.com/"))?;
    let rest = rest.split('?').next().unwrap_or(rest);
    let mut parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    // open.spotify.com/intl-ru/track/...
    if parts.first().is_some_and(|p| p.starts_with("intl-")) {
        parts.remove(0);
    }
    match parts.as_slice() {
        [kind, id, ..] if matches!(*kind, "track" | "album" | "playlist" | "artist") => {
            Some(format!("spotify:{kind}:{id}"))
        }
        _ => None,
    }
}

pub fn fmt_time(ms: u32) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_normalization() {
        assert_eq!(
            normalize_uri("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc")
                .as_deref(),
            Some("spotify:track:4uLU6hMCjMI75M1A2tKUQC")
        );
        assert_eq!(
            normalize_uri("https://open.spotify.com/intl-ru/album/abc").as_deref(),
            Some("spotify:album:abc")
        );
        assert_eq!(
            normalize_uri("spotify:playlist:xyz").as_deref(),
            Some("spotify:playlist:xyz")
        );
        assert_eq!(normalize_uri("radiohead"), None);
    }

    #[test]
    fn msg_roundtrip() {
        let m = ClientMsg {
            id: 7,
            req: Request::Seek { ms: 1000 },
        };
        let s = serde_json::to_string(&m).unwrap();
        let back: ClientMsg = serde_json::from_str(&s).unwrap();
        assert_eq!(back.id, 7);
        assert!(matches!(back.req, Request::Seek { ms: 1000 }));

        let r = ServerMsg::Reply {
            id: 1,
            resp: Response::Liked(true),
        };
        let s = serde_json::to_string(&r).unwrap();
        assert!(matches!(
            serde_json::from_str::<ServerMsg>(&s).unwrap(),
            ServerMsg::Reply { id: 1, .. }
        ));
    }

    #[test]
    fn time_format() {
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(329_000), "5:29");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
    }
}
