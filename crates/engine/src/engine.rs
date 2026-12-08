//! Ядро демона: сессия librespot, плееры, очередь, библиотека, Spotify Connect, события.
//!
//! Плееров два, у них общие микшер (громкость), эквалайзер и перехват звука:
//! - локальный — им управляет наша очередь;
//! - Connect — им управляет Spirc, когда демон выбран устройством в приложении Spotify.
//!
//! Spirc реагирует на события своего плеера (конец трека и т.п.), поэтому делить с ним
//! один плеер нельзя: он перебивал бы нашу очередь. Когда управление приходит с телефона,
//! локальный плеер ставится на паузу; когда трек включают здесь — Spirc отпускает управление.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use librespot_connect::{ConnectConfig, Spirc};
use librespot_core::authentication::Credentials;
use librespot_core::config::DeviceType;
use librespot_core::{Session, SessionConfig, SpotifyUri};
use librespot_playback::audio_backend;
use librespot_playback::config::{AudioFormat, Bitrate, PlayerConfig};
use librespot_playback::mixer::{self, Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent, PlayerEventChannel};
use serde::{Deserialize, Serialize};
use sp_proto::{
    Collection, Conn, Event, Lyrics as LyricsData, NoticeLevel, PlayerState, Repeat, Request,
    Response, Track, normalize_uri, now_ms, paths,
};
use tokio::sync::{Notify, broadcast};
use tracing::{info, warn};

use crate::auth::{self, WebToken};
use crate::config::{self, Config};
use crate::eq::{self, Equalizer};
use crate::meta;
use crate::queue::Queue;
use crate::spectrum::{Analyzer, FFT_SIZE, Tap, TapSink};
use crate::webapi::WebApi;

const LIBRARY_TTL: Duration = Duration::from_secs(10 * 60);
pub const LIKED_URI: &str = "spotify:collection:tracks";
const WAVE_POINTS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Local,
    Connect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    Local,
    Connect,
}

/// Что играет плеер Spotify Connect.
#[derive(Default)]
struct Remote {
    track: Option<Track>,
    playing: bool,
    loading: bool,
    position_ms: u32,
    position_at: u64,
    request_id: Option<u64>,
    liked: Option<bool>,
    shuffle: bool,
    repeat: Repeat,
    client: Option<String>,
}

impl Remote {
    fn position_now(&self) -> u32 {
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

pub struct Engine {
    cfg: Config,
    device_name: Option<String>,
    pub events: broadcast::Sender<Event>,
    pub spectrum_subs: AtomicUsize,
    pub wave_subs: AtomicUsize,
    pub shutdown: Notify,
    inner: Mutex<Inner>,
    session: RwLock<Option<Session>>,
    player: RwLock<Option<Arc<Player>>>,
    connect_player: RwLock<Option<Arc<Player>>>,
    spirc: RwLock<Option<Arc<Spirc>>>,
    mixer: Arc<dyn Mixer>,
    tap: Arc<Tap>,
    eq: Arc<Mutex<Equalizer>>,
    vocal_cut: Arc<std::sync::atomic::AtomicU8>,
    web: RwLock<Option<Arc<WebApi>>>,
    http: reqwest::Client,
    library: Mutex<Library>,
    lyrics: Mutex<Option<LyricsData>>,
    connecting: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Inner {
    queue: Queue,
    /// Состояние локального плеера (и общие поля: связь, громкость, эквалайзер).
    state: PlayerState,
    play_request_id: Option<u64>,
    /// Плеер остановлен (очередь кончилась) — `resume` перезапустит текущий трек.
    stopped: bool,
    mode: Mode,
    remote: Remote,
}

#[derive(Default, Serialize, Deserialize)]
struct Library {
    liked: Option<Vec<Track>>,
    playlists: Option<Vec<Collection>>,
    #[serde(skip)]
    liked_at: Option<Instant>,
    #[serde(skip)]
    playlists_at: Option<Instant>,
    #[serde(skip)]
    tracks: HashMap<String, (Instant, String, Vec<Track>)>,
}

impl Library {
    fn path() -> std::path::PathBuf {
        paths::cache_dir().join("library.json")
    }

    fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if let Ok(s) = serde_json::to_string(self) {
            let _ = std::fs::write(Self::path(), s);
        }
    }
}

fn vol_to_mixer(v: u8) -> u16 {
    (v.min(100) as u32 * u16::MAX as u32 / 100) as u16
}

fn mixer_to_vol(v: u16) -> u8 {
    ((v as u32 * 100 + u16::MAX as u32 / 2) / u16::MAX as u32) as u8
}

impl Engine {
    pub fn new(cfg: Config) -> Result<Arc<Self>> {
        let mixer_fn = mixer::find(None).context("нет программного микшера")?;
        let mixer = mixer_fn(MixerConfig::default()).map_err(|e| anyhow!("микшер: {e}"))?;
        let volume = auth::librespot_cache(&cfg)
            .ok()
            .and_then(|c| c.volume())
            .map(mixer_to_vol)
            .unwrap_or(cfg.volume);
        mixer.set_volume(vol_to_mixer(volume));

        let eq = Equalizer::new(&cfg.eq_preset, &cfg.eq_gains);
        let device_name = cfg.connect.then(|| {
            cfg.device_name
                .clone()
                .unwrap_or_else(config::default_device_name)
        });
        let (events, _) = broadcast::channel(512);
        let inner = Inner {
            state: PlayerState {
                volume,
                eq: eq.info(),
                device_name: device_name.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(Arc::new(Self {
            cfg,
            device_name,
            events,
            spectrum_subs: AtomicUsize::new(0),
            wave_subs: AtomicUsize::new(0),
            shutdown: Notify::new(),
            inner: Mutex::new(inner),
            session: RwLock::new(None),
            player: RwLock::new(None),
            connect_player: RwLock::new(None),
            spirc: RwLock::new(None),
            mixer,
            tap: Arc::new(Tap::default()),
            eq: Arc::new(Mutex::new(eq)),
            vocal_cut: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            web: RwLock::new(None),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
            library: Mutex::new(Library::load()),
            lyrics: Mutex::new(None),
            connecting: tokio::sync::Mutex::new(()),
        }))
    }

    /// Запускает фоновые задачи: подключение, сторож сессии, спектр.
    pub fn start(self: &Arc<Self>) {
        self.load_web_api();
        let me = self.clone();
        tokio::spawn(async move {
            me.connect().await;
        });
        let me = self.clone();
        tokio::spawn(async move { me.watchdog().await });
        let me = self.clone();
        tokio::spawn(async move { me.spectrum_loop().await });
    }

    // ---------- состояние и события ----------

    fn snapshot(inner: &Inner) -> PlayerState {
        let mut s = inner.state.clone();
        match inner.mode {
            Mode::Local => {
                s.up_next = inner.queue.upcoming(50);
                s.up_next_total = inner.queue.upcoming_len();
                s.shuffle = inner.queue.shuffle;
                s.repeat = inner.queue.repeat;
                s.context = inner.queue.context_name.clone();
            }
            Mode::Connect => {
                let r = &inner.remote;
                s.track = r.track.clone();
                s.playing = r.playing;
                s.loading = r.loading;
                s.position_ms = r.position_ms;
                s.position_at = r.position_at;
                s.liked = r.liked;
                s.shuffle = r.shuffle;
                s.repeat = r.repeat;
                s.up_next = vec![];
                s.up_next_total = 0;
                let who = r.client.clone().unwrap_or_else(|| "Spotify".into());
                s.context = Some(format!("Spotify Connect · {who}"));
                s.remote = Some(who);
            }
        }
        s
    }

    pub fn state(&self) -> PlayerState {
        Self::snapshot(&self.inner.lock().unwrap())
    }

    fn emit_state(&self, inner: &Inner) {
        let _ = self
            .events
            .send(Event::State(Box::new(Self::snapshot(inner))));
    }

    fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        let _ = self.events.send(Event::Notice {
            level,
            text: text.into(),
        });
    }

    fn update(&self, f: impl FnOnce(&mut Inner)) {
        let mut g = self.inner.lock().unwrap();
        f(&mut g);
        self.emit_state(&g);
    }

    /// Spirc, если сейчас управляет он.
    fn remote_spirc(&self) -> Option<Arc<Spirc>> {
        if self.inner.lock().unwrap().mode != Mode::Connect {
            return None;
        }
        self.spirc.read().unwrap().clone()
    }

    fn current_track(&self) -> Option<Track> {
        let g = self.inner.lock().unwrap();
        match g.mode {
            Mode::Local => g.state.track.clone(),
            Mode::Connect => g.remote.track.clone(),
        }
    }

    // ---------- подключение ----------

    fn load_web_api(&self) {
        let web = WebToken::load().map(|t| Arc::new(WebApi::new(t)));
        let has = web.is_some();
        *self.web.write().unwrap() = web;
        self.update(|i| i.state.web_api = has);
    }

    fn web(&self) -> Result<Arc<WebApi>> {
        self.web
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("Web API не настроен — запусти `sp login` и укажи Client ID"))
    }

    fn session(&self) -> Result<Session> {
        let s = self.session.read().unwrap().clone();
        match s {
            Some(s) if !s.is_invalid() => Ok(s),
            _ => {
                let conn = self.inner.lock().unwrap().state.conn.clone();
                match conn {
                    Conn::NeedLogin => bail!("не выполнен вход — запусти `sp login`"),
                    _ => bail!("нет соединения со Spotify, переподключаюсь…"),
                }
            }
        }
    }

    fn player(&self) -> Option<Arc<Player>> {
        self.player.read().unwrap().clone()
    }

    async fn connect(self: &Arc<Self>) {
        let _guard = self.connecting.lock().await;
        if self
            .session
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|s| !s.is_invalid())
        {
            return;
        }
        let Some(creds) = auth::stored_credentials(&self.cfg) else {
            self.update(|i| i.state.conn = Conn::NeedLogin);
            return;
        };
        self.update(|i| i.state.conn = Conn::Connecting);
        match self.open_session(creds).await {
            Ok(session) => {
                let user = session.username();
                info!("подключено как {user}");
                *self.session.write().unwrap() = Some(session);
                self.update(|i| {
                    i.state.conn = Conn::Online;
                    i.state.user = Some(user);
                });
                if let Ok(web) = self.web() {
                    let me = self.clone();
                    tokio::spawn(async move {
                        if let Ok(name) = web.me().await {
                            me.update(|i| i.state.user = Some(name));
                        }
                    });
                }
            }
            Err(e) => {
                warn!("подключение не удалось: {e:#}");
                let msg = format!("{e:#}");
                self.update(|i| i.state.conn = Conn::Error(msg));
            }
        }
    }

    /// Новая сессия, плееры на ней и (если включено) устройство Spotify Connect.
    async fn open_session(self: &Arc<Self>, creds: Credentials) -> Result<Session> {
        let cache = auth::librespot_cache(&self.cfg)?;
        let session = Session::new(SessionConfig::default(), Some(cache));
        match self.player() {
            Some(p) => p.set_session(session.clone()),
            None => {
                let p = self.create_player(session.clone(), Source::Local);
                *self.player.write().unwrap() = Some(p);
            }
        }

        if let Some(name) = self.device_name.clone() {
            let existing = self.connect_player.read().unwrap().clone();
            let cp = match existing {
                Some(p) => {
                    p.set_session(session.clone());
                    p
                }
                None => {
                    let p = self.create_player(session.clone(), Source::Connect);
                    *self.connect_player.write().unwrap() = Some(p.clone());
                    p
                }
            };
            let volume = self.inner.lock().unwrap().state.volume;
            let config = ConnectConfig {
                name,
                device_type: DeviceType::Computer,
                initial_volume: vol_to_mixer(volume),
                ..Default::default()
            };
            // Spirc сам подключает сессию
            match Spirc::new(
                config,
                session.clone(),
                creds.clone(),
                cp,
                self.mixer.clone(),
            )
            .await
            {
                Ok((spirc, task)) => {
                    tokio::spawn(task);
                    *self.spirc.write().unwrap() = Some(Arc::new(spirc));
                    auth::restrict(&auth::credentials_path());
                    return Ok(session);
                }
                Err(e) => {
                    warn!("Spotify Connect не запустился: {e}");
                    self.notice(
                        NoticeLevel::Warn,
                        format!("Spotify Connect не запустился: {e}"),
                    );
                    if !session.username().is_empty() && !session.is_invalid() {
                        return Ok(session);
                    }
                }
            }
        }

        session
            .connect(creds, true)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        auth::restrict(&auth::credentials_path());
        Ok(session)
    }

    fn create_player(self: &Arc<Self>, session: Session, src: Source) -> Arc<Player> {
        let config = PlayerConfig {
            bitrate: match self.cfg.bitrate {
                96 => Bitrate::Bitrate96,
                160 => Bitrate::Bitrate160,
                _ => Bitrate::Bitrate320,
            },
            gapless: true,
            normalisation: self.cfg.normalize,
            ..Default::default()
        };
        let backend = audio_backend::find(None).expect("аудиовыход rodio");
        let tap = self.tap.clone();
        let eq = self.eq.clone();
        let vocal_cut = self.vocal_cut.clone();
        let player = Player::new(config, session, self.mixer.get_soft_volume(), move || {
            Box::new(TapSink {
                inner: backend(None, AudioFormat::F32),
                tap,
                eq,
                vocal: crate::vocal::VocalRemover::new(),
                vocal_cut,
            })
        });
        let rx = player.get_player_event_channel();
        let me = self.clone();
        tokio::spawn(async move {
            match src {
                Source::Local => me.player_events(rx).await,
                Source::Connect => me.connect_events(rx).await,
            }
        });
        player
    }

    async fn watchdog(self: Arc<Self>) {
        let mut backoff = 2u64;
        loop {
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            let conn = self.inner.lock().unwrap().state.conn.clone();
            let dead = self
                .session
                .read()
                .unwrap()
                .as_ref()
                .is_none_or(|s| s.is_invalid());
            if dead && !matches!(conn, Conn::NeedLogin) {
                self.connect().await;
                let ok = matches!(self.inner.lock().unwrap().state.conn, Conn::Online);
                backoff = if ok { 2 } else { (backoff * 2).min(60) };
            } else {
                backoff = 2;
            }
        }
    }

    async fn spectrum_loop(self: Arc<Self>) {
        let mut analyzer = Analyzer::new();
        let mut tick = tokio::time::interval(Duration::from_millis(33));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let spectrum = self.spectrum_subs.load(Ordering::Relaxed) > 0;
            let wave = self.wave_subs.load(Ordering::Relaxed) > 0;
            if !spectrum && !wave {
                continue;
            }
            let window = self.tap.window(FFT_SIZE);
            if wave {
                if let Some(w) = &window {
                    // последние 1024 сэмпла, каждый второй
                    let tail = &w[w.len() - WAVE_POINTS * 2..];
                    let pts: Vec<i8> = tail
                        .iter()
                        .step_by(2)
                        .map(|v| (v * 127.0).clamp(-127.0, 127.0) as i8)
                        .collect();
                    let _ = self.events.send(Event::Wave(pts));
                }
            }
            if spectrum {
                if let Some(bands) = analyzer.frame(window.as_deref()) {
                    let _ = self.events.send(Event::Spectrum(bands));
                }
            }
        }
    }

    // ---------- локальный плеер ----------

    async fn player_events(self: Arc<Self>, mut rx: PlayerEventChannel) {
        while let Some(ev) = rx.recv().await {
            if let PlayerEvent::PlayRequestIdChanged { play_request_id } = ev {
                self.inner.lock().unwrap().play_request_id = Some(play_request_id);
                continue;
            }
            // события от предыдущей загрузки игнорируем
            if let Some(id) = ev.get_play_request_id() {
                if self
                    .inner
                    .lock()
                    .unwrap()
                    .play_request_id
                    .is_some_and(|cur| cur != id)
                {
                    continue;
                }
            }
            match ev {
                PlayerEvent::Playing { position_ms, .. } => self.update(|i| {
                    i.state.playing = true;
                    i.state.loading = false;
                    i.stopped = false;
                    i.state.position_ms = position_ms;
                    i.state.position_at = now_ms();
                }),
                PlayerEvent::Paused { position_ms, .. } => self.update(|i| {
                    i.state.playing = false;
                    i.state.loading = false;
                    i.state.position_ms = position_ms;
                    i.state.position_at = now_ms();
                }),
                PlayerEvent::Loading { position_ms, .. } => self.update(|i| {
                    i.state.loading = true;
                    i.state.position_ms = position_ms;
                    i.state.position_at = now_ms();
                }),
                PlayerEvent::Seeked { position_ms, .. }
                | PlayerEvent::PositionCorrection { position_ms, .. } => self.update(|i| {
                    i.state.position_ms = position_ms;
                    i.state.position_at = now_ms();
                }),
                PlayerEvent::TrackChanged { audio_item } => {
                    let fresh = meta::from_audio_item(&audio_item);
                    self.update(|i| {
                        i.queue.patch_current(|t| merge_track(t, &fresh));
                        if let Some(t) = i.state.track.as_mut() {
                            merge_track(t, &fresh);
                        }
                    });
                }
                PlayerEvent::TimeToPreloadNextTrack { .. } => {
                    let next = self.inner.lock().unwrap().queue.peek_next().cloned();
                    if let (Some(next), Some(player)) = (next, self.player()) {
                        if let Ok(uri) = SpotifyUri::from_uri(&next.uri) {
                            player.preload(uri);
                        }
                    }
                }
                PlayerEvent::EndOfTrack { .. } => self.skip(true),
                PlayerEvent::Unavailable { .. } => {
                    let name = self
                        .inner
                        .lock()
                        .unwrap()
                        .state
                        .track
                        .as_ref()
                        .map(|t| t.name.clone());
                    self.notice(
                        NoticeLevel::Warn,
                        format!("недоступен: {}", name.unwrap_or_default()),
                    );
                    self.skip(true);
                }
                PlayerEvent::Stopped { .. } => self.update(|i| {
                    i.state.playing = false;
                    i.state.loading = false;
                }),
                _ => {}
            }
        }
    }

    // ---------- плеер Spotify Connect ----------

    async fn connect_events(self: Arc<Self>, mut rx: PlayerEventChannel) {
        while let Some(ev) = rx.recv().await {
            if let PlayerEvent::PlayRequestIdChanged { play_request_id } = ev {
                self.inner.lock().unwrap().remote.request_id = Some(play_request_id);
                continue;
            }
            if let Some(id) = ev.get_play_request_id() {
                if self
                    .inner
                    .lock()
                    .unwrap()
                    .remote
                    .request_id
                    .is_some_and(|cur| cur != id)
                {
                    continue;
                }
            }
            match ev {
                PlayerEvent::SessionConnected { .. } => self.enter_connect(),
                PlayerEvent::SessionDisconnected { .. } => self.leave_connect(true),
                PlayerEvent::SessionClientChanged { client_name, .. } => {
                    if !client_name.is_empty() {
                        self.update(|i| i.remote.client = Some(client_name));
                    }
                }
                PlayerEvent::Playing { position_ms, .. } => self.update(|i| {
                    i.remote.playing = true;
                    i.remote.loading = false;
                    i.remote.position_ms = position_ms;
                    i.remote.position_at = now_ms();
                }),
                PlayerEvent::Paused { position_ms, .. } => self.update(|i| {
                    i.remote.playing = false;
                    i.remote.loading = false;
                    i.remote.position_ms = position_ms;
                    i.remote.position_at = now_ms();
                }),
                PlayerEvent::Loading { position_ms, .. } => self.update(|i| {
                    i.remote.loading = true;
                    i.remote.position_ms = position_ms;
                    i.remote.position_at = now_ms();
                }),
                PlayerEvent::Seeked { position_ms, .. }
                | PlayerEvent::PositionCorrection { position_ms, .. } => self.update(|i| {
                    i.remote.position_ms = position_ms;
                    i.remote.position_at = now_ms();
                }),
                PlayerEvent::Stopped { .. } => self.update(|i| {
                    i.remote.playing = false;
                    i.remote.loading = false;
                }),
                PlayerEvent::TrackChanged { audio_item } => {
                    let t = meta::from_audio_item(&audio_item);
                    let uri = t.uri.clone();
                    let active = {
                        let mut g = self.inner.lock().unwrap();
                        let same = g.remote.track.as_ref().is_some_and(|old| old.uri == uri);
                        g.remote.track = Some(t.clone());
                        if !same {
                            g.remote.liked = None;
                        }
                        self.emit_state(&g);
                        (g.mode == Mode::Connect && !same).then_some(())
                    };
                    if active.is_some() {
                        *self.lyrics.lock().unwrap() = None;
                        let _ = self.events.send(Event::TrackStarted(t));
                        self.refresh_liked(uri);
                    }
                }
                PlayerEvent::VolumeChanged { volume } => {
                    self.update(|i| i.state.volume = mixer_to_vol(volume));
                }
                PlayerEvent::ShuffleChanged { shuffle } => {
                    self.update(|i| i.remote.shuffle = shuffle)
                }
                PlayerEvent::RepeatChanged { context, track } => self.update(|i| {
                    i.remote.repeat = if track {
                        Repeat::One
                    } else if context {
                        Repeat::All
                    } else {
                        Repeat::Off
                    };
                }),
                PlayerEvent::Unavailable { .. } => {
                    self.notice(NoticeLevel::Warn, "трек недоступен");
                }
                _ => {}
            }
        }
    }

    /// Устройство выбрали в приложении Spotify — локальная очередь встаёт на паузу.
    fn enter_connect(self: &Arc<Self>) {
        let was_local = {
            let mut g = self.inner.lock().unwrap();
            let was = g.mode == Mode::Local;
            if was && g.state.playing {
                if let Some(p) = self.player() {
                    p.pause();
                }
                let pos = g.state.position_now();
                g.state.playing = false;
                g.state.position_ms = pos;
                g.state.position_at = now_ms();
            }
            g.mode = Mode::Connect;
            self.emit_state(&g);
            was
        };
        if was_local {
            *self.lyrics.lock().unwrap() = None;
            self.notice(NoticeLevel::Info, "управление перешло в Spotify Connect");
            if let Some(uri) = self.current_track().map(|t| t.uri) {
                self.refresh_liked(uri);
            }
        }
    }

    fn leave_connect(&self, announce: bool) {
        let was = {
            let mut g = self.inner.lock().unwrap();
            let was = g.mode == Mode::Connect;
            g.mode = Mode::Local;
            g.remote.client = None;
            g.remote.playing = false;
            self.emit_state(&g);
            was
        };
        if was {
            *self.lyrics.lock().unwrap() = None;
            if announce {
                self.notice(NoticeLevel::Info, "Spotify Connect отпустил управление");
            }
        }
    }

    /// Включаем что-то здесь, пока управляет телефон: забираем управление себе.
    fn take_over(&self) {
        if let Some(spirc) = self.remote_spirc() {
            let _ = spirc.disconnect(true);
            self.leave_connect(false);
        }
    }

    fn remote_only(&self) -> Result<()> {
        if self.inner.lock().unwrap().mode == Mode::Connect {
            bail!(
                "сейчас управляет Spotify Connect — включи трек здесь, чтобы вернуть свою очередь"
            );
        }
        Ok(())
    }

    // ---------- действия локального плеера ----------

    /// Загружает трек в плеер. Вызывать под замком `inner`.
    fn load_locked(self: &Arc<Self>, inner: &mut Inner, track: Track, position_ms: u32) {
        let Some(player) = self.player() else {
            self.notice(NoticeLevel::Error, "плеер ещё не готов — нет соединения");
            return;
        };
        let uri = match SpotifyUri::from_uri(&track.uri) {
            Ok(u) => u,
            Err(e) => {
                self.notice(NoticeLevel::Error, format!("плохой URI {}: {e}", track.uri));
                return;
            }
        };
        player.load(uri, true, position_ms);
        inner.stopped = false;
        inner.state.loading = true;
        inner.state.playing = true;
        inner.state.position_ms = position_ms;
        inner.state.position_at = now_ms();
        inner.state.liked = None;
        inner.state.track = Some(track.clone());
        *self.lyrics.lock().unwrap() = None;
        let _ = self.events.send(Event::TrackStarted(track.clone()));
        self.emit_state(inner);
        self.refresh_liked(track.uri);
    }

    fn refresh_liked(self: &Arc<Self>, uri: String) {
        let Ok(web) = self.web() else { return };
        let me = self.clone();
        tokio::spawn(async move {
            if let Ok(saved) = web.is_saved(&uri).await {
                me.update(|i| set_liked(i, &uri, saved));
            }
        });
    }

    fn skip(self: &Arc<Self>, auto: bool) {
        let mut g = self.inner.lock().unwrap();
        match g.queue.advance(auto) {
            Some(t) => self.load_locked(&mut g, t, 0),
            None => {
                if let Some(p) = self.player() {
                    p.stop();
                }
                g.stopped = true;
                g.state.playing = false;
                g.state.loading = false;
                g.state.position_ms = 0;
                g.state.position_at = now_ms();
                // оставляем последний трек на экране, чтобы можно было запустить заново
                if let Some(t) = g.state.track.clone() {
                    g.queue.set_single(t);
                }
                self.emit_state(&g);
                if !auto {
                    self.notice(NoticeLevel::Info, "очередь закончилась");
                }
            }
        }
    }

    fn play_list(
        self: &Arc<Self>,
        tracks: Vec<Track>,
        index: usize,
        context: Option<String>,
    ) -> Result<()> {
        if tracks.is_empty() {
            bail!("пусто — нечего играть");
        }
        self.take_over();
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.queue.set_context(tracks, index, context) {
            self.load_locked(&mut g, t, 0);
        }
        Ok(())
    }

    // ---------- библиотека ----------

    async fn liked(self: &Arc<Self>) -> Result<Vec<Track>> {
        let (cached, fresh) = {
            let lib = self.library.lock().unwrap();
            (
                lib.liked.clone(),
                lib.liked_at.is_some_and(|t| t.elapsed() < LIBRARY_TTL),
            )
        };
        if let Some(c) = cached {
            if !fresh {
                // отдаём кэш сразу, обновляем в фоне
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.fetch_liked().await;
                });
            }
            return Ok(c);
        }
        self.fetch_liked().await
    }

    async fn fetch_liked(&self) -> Result<Vec<Track>> {
        let tracks = self.web()?.liked().await?;
        let mut lib = self.library.lock().unwrap();
        lib.liked = Some(tracks.clone());
        lib.liked_at = Some(Instant::now());
        lib.save();
        Ok(tracks)
    }

    async fn playlists(self: &Arc<Self>) -> Result<Vec<Collection>> {
        let (cached, fresh) = {
            let lib = self.library.lock().unwrap();
            (
                lib.playlists.clone(),
                lib.playlists_at.is_some_and(|t| t.elapsed() < LIBRARY_TTL),
            )
        };
        if let Some(c) = cached {
            if !fresh {
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.fetch_playlists().await;
                });
            }
            return Ok(c);
        }
        self.fetch_playlists().await
    }

    async fn fetch_playlists(&self) -> Result<Vec<Collection>> {
        let list = self.web()?.playlists().await?;
        let mut lib = self.library.lock().unwrap();
        lib.playlists = Some(list.clone());
        lib.playlists_at = Some(Instant::now());
        lib.save();
        Ok(list)
    }

    /// Треки по URI: трек, альбом, плейлист, артист (топ), Liked Songs.
    async fn resolve(self: &Arc<Self>, uri: &str) -> Result<(String, Vec<Track>)> {
        if uri == LIKED_URI {
            return Ok(("Любимые треки".into(), self.liked().await?));
        }
        if let Some((at, title, tracks)) = self.library.lock().unwrap().tracks.get(uri) {
            if at.elapsed() < LIBRARY_TTL {
                return Ok((title.clone(), tracks.clone()));
            }
        }
        let parsed = SpotifyUri::from_uri(uri).map_err(|e| anyhow!("плохой URI {uri}: {e}"))?;
        let session = self.session()?;
        let (title, tracks) = match &parsed {
            SpotifyUri::Track { .. } => {
                let t = meta::track(&session, &parsed).await?;
                (t.name.clone(), vec![t])
            }
            SpotifyUri::Album { .. } => match self.web() {
                Ok(web) => match web.album(uri.rsplit(':').next().unwrap_or_default()).await {
                    Ok(r) => r,
                    Err(_) => meta::album(&session, &parsed).await?,
                },
                Err(_) => meta::album(&session, &parsed).await?,
            },
            SpotifyUri::Playlist { .. } => meta::playlist(&session, &parsed).await?,
            SpotifyUri::Artist { .. } => meta::artist_top(&session, &parsed).await?,
            _ => bail!("этот тип пока не поддерживается: {uri}"),
        };
        if !matches!(parsed, SpotifyUri::Track { .. }) {
            self.library.lock().unwrap().tracks.insert(
                uri.to_string(),
                (Instant::now(), title.clone(), tracks.clone()),
            );
        }
        Ok((title, tracks))
    }

    // ---------- запросы ----------

    pub async fn handle(self: &Arc<Self>, req: Request) -> Response {
        match self.handle_inner(req).await {
            Ok(r) => r,
            Err(e) => Response::Error(format!("{e:#}")),
        }
    }

    async fn handle_inner(self: &Arc<Self>, req: Request) -> Result<Response> {
        use Request::*;
        // пока управляет телефон, транспорт идёт через Spirc
        if let Some(spirc) = self.remote_spirc() {
            if let Some(r) = self.handle_remote(&spirc, &req)? {
                return Ok(r);
            }
        }
        Ok(match req {
            Status => Response::State(Box::new(self.state())),
            Subscribe { .. } => Response::Ok,
            Play { uri } => {
                let uri = normalize_uri(&uri)
                    .ok_or_else(|| anyhow!("не похоже на ссылку Spotify: {uri}"))?;
                let (title, tracks) = self.resolve(&uri).await?;
                let ctx = (!uri.starts_with("spotify:track:")).then_some(title);
                self.play_list(tracks, 0, ctx)?;
                Response::Ok
            }
            PlayTracks {
                tracks,
                index,
                context,
            } => {
                self.play_list(tracks, index, context)?;
                Response::Ok
            }
            Enqueue { tracks } => {
                self.remote_only()?;
                let n = tracks.len();
                self.update(|i| i.queue.enqueue(tracks));
                self.notice(NoticeLevel::Info, format!("+ в очередь: {n}"));
                Response::Ok
            }
            EnqueueUri { uri } => {
                self.remote_only()?;
                let uri =
                    normalize_uri(&uri).ok_or_else(|| anyhow!("не похоже на ссылку Spotify"))?;
                let (title, tracks) = self.resolve(&uri).await?;
                let n = tracks.len();
                self.update(|i| i.queue.enqueue(tracks));
                self.notice(NoticeLevel::Info, format!("+ в очередь: {title} ({n})"));
                Response::Ok
            }
            JumpTo { index } => {
                self.remote_only()?;
                let mut g = self.inner.lock().unwrap();
                if let Some(t) = g.queue.jump_to(index) {
                    self.load_locked(&mut g, t, 0);
                }
                Response::Ok
            }
            ClearQueue => {
                self.remote_only()?;
                self.update(|i| i.queue.clear_upcoming());
                Response::Ok
            }
            Toggle => {
                let playing = self.inner.lock().unwrap().state.playing;
                self.set_playing(!playing);
                Response::Ok
            }
            Pause => {
                self.set_playing(false);
                Response::Ok
            }
            Resume => {
                self.set_playing(true);
                Response::Ok
            }
            Next => {
                self.skip(false);
                Response::Ok
            }
            Prev => {
                let mut g = self.inner.lock().unwrap();
                if g.state.position_now() > 3000 || g.stopped {
                    if let Some(t) = g.state.track.clone() {
                        if g.stopped {
                            self.load_locked(&mut g, t, 0);
                        } else if let Some(p) = self.player() {
                            p.seek(0);
                            g.state.position_ms = 0;
                            g.state.position_at = now_ms();
                            self.emit_state(&g);
                        }
                    }
                } else if let Some(t) = g.queue.back() {
                    self.load_locked(&mut g, t, 0);
                }
                Response::Ok
            }
            Seek { ms } => {
                self.seek(ms);
                Response::Ok
            }
            SeekBy { delta_ms } => {
                let pos = self.inner.lock().unwrap().state.position_now() as i64;
                self.seek((pos + delta_ms).max(0) as u32);
                Response::Ok
            }
            Volume { level } => {
                self.set_volume(level);
                Response::Ok
            }
            VolumeBy { delta } => {
                let v = self.inner.lock().unwrap().state.volume as i16;
                self.set_volume((v + delta).clamp(0, 100) as u8);
                Response::Ok
            }
            Shuffle { on } => {
                self.update(|i| {
                    let v = on.unwrap_or(!i.queue.shuffle);
                    i.queue.set_shuffle(v);
                });
                Response::Ok
            }
            Repeat { mode } => {
                self.update(|i| i.queue.repeat = mode.unwrap_or(i.queue.repeat.cycle()));
                Response::Ok
            }
            Like { uri, on } => {
                let web = self.web()?;
                let (uri, current_liked) = match uri {
                    Some(u) => (u, None),
                    None => {
                        let st = self.state();
                        let t = st.track.ok_or_else(|| anyhow!("ничего не играет"))?;
                        (t.uri, st.liked)
                    }
                };
                let target = match on.or(current_liked.map(|l| !l)) {
                    Some(v) => v,
                    None => !web.is_saved(&uri).await?,
                };
                web.set_saved(&uri, target).await?;
                self.update(|i| set_liked(i, &uri, target));
                // любимые изменились — обновим кэш в фоне
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.fetch_liked().await;
                });
                Response::Liked(target)
            }
            Search { query } => Response::Search(self.web()?.search(&query).await?),
            Liked => Response::Tracks {
                title: "Любимые треки".into(),
                tracks: self.liked().await?,
            },
            Playlists => Response::Collections(self.playlists().await?),
            Tracks { uri } => {
                let (title, tracks) = self.resolve(&uri).await?;
                Response::Tracks { title, tracks }
            }
            Lyrics => {
                let Some(track) = self.current_track() else {
                    return Ok(Response::Lyrics(None));
                };
                if let Some(l) = self.lyrics.lock().unwrap().clone() {
                    if l.track_uri == track.uri {
                        return Ok(Response::Lyrics(Some(l)));
                    }
                }
                let l = crate::lyrics::fetch(&self.http, &track).await?;
                if let Some(l) = &l {
                    *self.lyrics.lock().unwrap() = Some(l.clone());
                }
                Response::Lyrics(l)
            }
            Vocals { cut } => {
                let cut = cut.min(100);
                self.vocal_cut.store(cut, Ordering::Relaxed);
                self.update(|i| i.state.vocal_cut = cut);
                Response::Ok
            }
            Eq { preset, gains } => {
                self.set_eq(preset, gains)?;
                Response::State(Box::new(self.state()))
            }
            Devices => {
                let mut list = self.web()?.devices().await?;
                for d in &mut list {
                    d.this = self.device_name.as_deref() == Some(d.name.as_str());
                }
                // сначала активное, потом это устройство, потом по имени
                list.sort_by(|a, b| {
                    (!a.active, !a.this, a.name.to_lowercase()).cmp(&(
                        !b.active,
                        !b.this,
                        b.name.to_lowercase(),
                    ))
                });
                Response::Devices(list)
            }
            Transfer { device_id } => {
                self.transfer(&device_id).await?;
                Response::Ok
            }
            Reload => {
                self.load_web_api();
                let dead = self
                    .session
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|s| s.is_invalid());
                if dead {
                    self.connect().await;
                }
                Response::State(Box::new(self.state()))
            }
            Shutdown => {
                self.shutdown.notify_waiters();
                Response::Ok
            }
        })
    }

    /// Транспортные команды в режиме Spotify Connect. `None` — команду обрабатываем как обычно.
    fn handle_remote(&self, spirc: &Spirc, req: &Request) -> Result<Option<Response>> {
        use Request::*;
        let fail = |e: librespot_core::Error| anyhow!("Spotify Connect: {e}");
        match req {
            Toggle => {
                spirc.play_pause().map_err(fail)?;
                self.update(|i| {
                    let pos = i.remote.position_now();
                    i.remote.playing = !i.remote.playing;
                    i.remote.position_ms = pos;
                    i.remote.position_at = now_ms();
                });
            }
            Pause => spirc.pause().map_err(fail)?,
            Resume => spirc.play().map_err(fail)?,
            Next => spirc.next().map_err(fail)?,
            Prev => spirc.prev().map_err(fail)?,
            Seek { ms } => self.remote_seek(spirc, *ms)?,
            SeekBy { delta_ms } => {
                let pos = self.inner.lock().unwrap().remote.position_now() as i64;
                self.remote_seek(spirc, (pos + delta_ms).max(0) as u32)?;
            }
            Volume { level } => self.remote_volume(spirc, *level)?,
            VolumeBy { delta } => {
                let v = self.inner.lock().unwrap().state.volume as i16;
                self.remote_volume(spirc, (v + delta).clamp(0, 100) as u8)?;
            }
            Shuffle { on } => {
                let v = on.unwrap_or(!self.inner.lock().unwrap().remote.shuffle);
                spirc.shuffle(v).map_err(fail)?;
                self.update(|i| i.remote.shuffle = v);
            }
            Repeat { mode } => {
                let next = mode.unwrap_or(self.inner.lock().unwrap().remote.repeat.cycle());
                match next {
                    sp_proto::Repeat::Off => {
                        spirc.repeat_track(false).map_err(fail)?;
                        spirc.repeat(false).map_err(fail)?;
                    }
                    sp_proto::Repeat::All => {
                        spirc.repeat_track(false).map_err(fail)?;
                        spirc.repeat(true).map_err(fail)?;
                    }
                    sp_proto::Repeat::One => spirc.repeat_track(true).map_err(fail)?,
                }
                self.update(|i| i.remote.repeat = next);
            }
            _ => return Ok(None),
        }
        Ok(Some(Response::Ok))
    }

    fn remote_seek(&self, spirc: &Spirc, ms: u32) -> Result<()> {
        spirc
            .set_position_ms(ms)
            .map_err(|e| anyhow!("Spotify Connect: {e}"))?;
        self.update(|i| {
            i.remote.position_ms = ms;
            i.remote.position_at = now_ms();
        });
        Ok(())
    }

    fn remote_volume(&self, spirc: &Spirc, level: u8) -> Result<()> {
        spirc
            .set_volume(vol_to_mixer(level))
            .map_err(|e| anyhow!("Spotify Connect: {e}"))?;
        self.update(|i| i.state.volume = level.min(100));
        Ok(())
    }

    /// Переносит музыку на устройство Spotify Connect.
    async fn transfer(self: &Arc<Self>, device_id: &str) -> Result<()> {
        let web = self.web()?;
        let devices = web.devices().await?;
        let target = devices
            .iter()
            .find(|d| d.id == device_id)
            .ok_or_else(|| anyhow!("устройство пропало из списка — обнови его"))?;
        if target.restricted {
            bail!("«{}» не даёт управлять собой удалённо", target.name);
        }
        let is_self = self.device_name.as_deref() == Some(target.name.as_str());
        let (mode, local) = {
            let g = self.inner.lock().unwrap();
            let local = g.state.track.as_ref().map(|t| {
                let mut uris = vec![t.uri.clone()];
                uris.extend(g.queue.upcoming(99).into_iter().map(|t| t.uri));
                (uris, g.state.position_now(), g.state.playing)
            });
            (g.mode, local)
        };
        if is_self {
            match (mode, &local) {
                (Mode::Connect, _) => self.notice(NoticeLevel::Info, "музыка уже играет здесь"),
                (Mode::Local, Some((_, _, true))) => bail!("здесь уже играет своя очередь"),
                _ => {
                    // Spirc получит управление и включит то, что играло на аккаунте
                    web.transfer(device_id, true).await?;
                    self.notice(NoticeLevel::Info, "перенёс музыку сюда");
                }
            }
            return Ok(());
        }
        match (mode, local) {
            (Mode::Local, Some((uris, pos, _))) => {
                // своя очередь не видна Spotify — отправляем её треки на устройство
                web.play_on(device_id, &uris, pos).await?;
                self.set_playing(false);
            }
            _ => web.transfer(device_id, true).await?,
        }
        self.notice(NoticeLevel::Info, format!("▶ играет на «{}»", target.name));
        Ok(())
    }

    fn set_eq(&self, preset: Option<String>, gains: Option<Vec<f32>>) -> Result<()> {
        let (name, gains) = match (preset, gains) {
            (Some(p), _) => {
                let p = p.to_lowercase();
                let g = eq::preset(&p).ok_or_else(|| {
                    let names: Vec<&str> = eq::PRESETS.iter().map(|(n, _)| *n).collect();
                    anyhow!("нет такого пресета: {p}. Есть: {}", names.join(", "))
                })?;
                (p, g.to_vec())
            }
            (None, Some(g)) => {
                if g.len() != eq::BANDS {
                    bail!(
                        "нужно {} значений в дБ: 60 Гц, 250 Гц, 1 кГц, 4 кГц, 12 кГц",
                        eq::BANDS
                    );
                }
                ("custom".to_string(), g)
            }
            (None, None) => return Ok(()),
        };
        let info = {
            let mut eq = self.eq.lock().unwrap();
            eq.set(&name, &gains);
            eq.info()
        };
        self.update(|i| i.state.eq = info.clone());
        // запоминаем в конфиге, не трогая остальные настройки
        if let Ok(mut cfg) = Config::load() {
            cfg.eq_preset = info.name;
            cfg.eq_gains = info.gains;
            let _ = cfg.save();
        }
        Ok(())
    }

    fn set_playing(self: &Arc<Self>, play: bool) {
        let mut g = self.inner.lock().unwrap();
        let Some(player) = self.player() else { return };
        if g.state.track.is_none() {
            return;
        }
        if play && g.stopped {
            if let Some(t) = g.state.track.clone() {
                self.load_locked(&mut g, t, 0);
            }
            return;
        }
        let pos = g.state.position_now();
        if play {
            player.play();
        } else {
            player.pause();
        }
        // оптимистично, плеер подтвердит событием
        g.state.playing = play;
        g.state.position_ms = pos;
        g.state.position_at = now_ms();
        self.emit_state(&g);
    }

    fn seek(&self, ms: u32) {
        let mut g = self.inner.lock().unwrap();
        let Some(player) = self.player() else { return };
        let Some(t) = &g.state.track else { return };
        let ms = ms.min(t.duration_ms.saturating_sub(500));
        player.seek(ms);
        g.state.position_ms = ms;
        g.state.position_at = now_ms();
        self.emit_state(&g);
    }

    fn set_volume(&self, level: u8) {
        let level = level.min(100);
        self.mixer.set_volume(vol_to_mixer(level));
        if let Some(cache) = self
            .session
            .read()
            .unwrap()
            .as_ref()
            .and_then(|s| s.cache().cloned())
        {
            cache.save_volume(vol_to_mixer(level));
        }
        self.update(|i| i.state.volume = level);
    }

    pub fn stop_playback(&self) {
        if let Some(spirc) = self.spirc.read().unwrap().clone() {
            let _ = spirc.shutdown();
        }
        if let Some(p) = self.player() {
            p.stop();
        }
        if let Some(p) = self.connect_player.read().unwrap().clone() {
            p.stop();
        }
    }
}

fn set_liked(i: &mut Inner, uri: &str, saved: bool) {
    if i.state.track.as_ref().is_some_and(|t| t.uri == uri) {
        i.state.liked = Some(saved);
    }
    if i.remote.track.as_ref().is_some_and(|t| t.uri == uri) {
        i.remote.liked = Some(saved);
    }
}

/// Дополняет трек данными из плеера, не затирая уже известное.
fn merge_track(t: &mut Track, fresh: &Track) {
    if t.uri != fresh.uri {
        return;
    }
    if t.cover.is_none() {
        t.cover = fresh.cover.clone();
    }
    if t.cover_small.is_none() {
        t.cover_small = fresh.cover_small.clone();
    }
    if t.artists.is_empty() {
        t.artists = fresh.artists.clone();
    }
    if t.album.is_empty() {
        t.album = fresh.album.clone();
    }
    if t.duration_ms == 0 {
        t.duration_ms = fresh.duration_ms;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_roundtrip() {
        for v in [0u8, 1, 35, 50, 70, 99, 100] {
            assert_eq!(mixer_to_vol(vol_to_mixer(v)), v);
        }
    }
}
