//! Ядро демона: сессия librespot, плеер, очередь, библиотека, события.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use librespot_core::{Session, SessionConfig, SpotifyUri};
use librespot_playback::audio_backend;
use librespot_playback::config::{AudioFormat, Bitrate, PlayerConfig};
use librespot_playback::mixer::{self, Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent, PlayerEventChannel};
use serde::{Deserialize, Serialize};
use sp_proto::{
    Collection, Conn, Event, Lyrics as LyricsData, NoticeLevel, PlayerState, Request, Response,
    Track, normalize_uri, now_ms, paths,
};
use tokio::sync::{Notify, broadcast};
use tracing::{info, warn};

use crate::auth::{self, WebToken};
use crate::config::Config;
use crate::meta;
use crate::queue::Queue;
use crate::spectrum::{Analyzer, FFT_SIZE, Tap, TapSink};
use crate::webapi::WebApi;

const LIBRARY_TTL: Duration = Duration::from_secs(10 * 60);
pub const LIKED_URI: &str = "spotify:collection:tracks";

pub struct Engine {
    cfg: Config,
    pub events: broadcast::Sender<Event>,
    pub spectrum_subs: AtomicUsize,
    pub shutdown: Notify,
    inner: Mutex<Inner>,
    session: RwLock<Option<Session>>,
    player: RwLock<Option<Arc<Player>>>,
    mixer: Arc<dyn Mixer>,
    tap: Arc<Tap>,
    web: RwLock<Option<Arc<WebApi>>>,
    http: reqwest::Client,
    library: Mutex<Library>,
    lyrics: Mutex<Option<LyricsData>>,
    connecting: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Inner {
    queue: Queue,
    state: PlayerState,
    play_request_id: Option<u64>,
    /// Плеер остановлен (очередь кончилась) — `resume` перезапустит текущий трек.
    stopped: bool,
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

impl Engine {
    pub fn new(cfg: Config) -> Result<Arc<Self>> {
        let mixer_fn = mixer::find(None).context("нет программного микшера")?;
        let mixer = mixer_fn(MixerConfig::default()).map_err(|e| anyhow!("микшер: {e}"))?;
        let volume = auth::librespot_cache(&cfg)
            .ok()
            .and_then(|c| c.volume())
            .map(|v| (v as u32 * 100 / u16::MAX as u32) as u8)
            .unwrap_or(cfg.volume);
        mixer.set_volume(vol_to_mixer(volume));

        let (events, _) = broadcast::channel(512);
        let inner = Inner {
            state: PlayerState {
                volume,
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(Arc::new(Self {
            cfg,
            events,
            spectrum_subs: AtomicUsize::new(0),
            shutdown: Notify::new(),
            inner: Mutex::new(inner),
            session: RwLock::new(None),
            player: RwLock::new(None),
            mixer,
            tap: Arc::new(Tap::default()),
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
        s.up_next = inner.queue.upcoming(50);
        s.up_next_total = inner.queue.upcoming_len();
        s.shuffle = inner.queue.shuffle;
        s.repeat = inner.queue.repeat;
        s.context = inner.queue.context_name.clone();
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
        let result: Result<Session> = async {
            let cache = auth::librespot_cache(&self.cfg)?;
            let session = Session::new(SessionConfig::default(), Some(cache));
            session
                .connect(creds, true)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            auth::restrict(&auth::credentials_path());
            Ok(session)
        }
        .await;
        match result {
            Ok(session) => {
                let user = session.username();
                info!("подключено как {user}");
                let existing = self.player();
                match existing {
                    Some(p) => p.set_session(session.clone()),
                    None => self.create_player(session.clone()),
                }
                *self.session.write().unwrap() = Some(session);
                self.update(|i| {
                    i.state.conn = Conn::Online;
                    i.state.user = Some(user);
                });
                // имя для приветствия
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

    fn create_player(self: &Arc<Self>, session: Session) {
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
        let player = Player::new(config, session, self.mixer.get_soft_volume(), move || {
            Box::new(TapSink {
                inner: backend(None, AudioFormat::F32),
                tap,
            })
        });
        let rx = player.get_player_event_channel();
        *self.player.write().unwrap() = Some(player);
        let me = self.clone();
        tokio::spawn(async move { me.player_events(rx).await });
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
            if self.spectrum_subs.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let window = self.tap.window(FFT_SIZE);
            if let Some(bands) = analyzer.frame(window.as_deref()) {
                let _ = self.events.send(Event::Spectrum(bands));
            }
        }
    }

    // ---------- плеер ----------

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
                            if t.uri == fresh.uri {
                                merge_track(t, &fresh);
                            }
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
                me.update(|i| {
                    if i.state.track.as_ref().is_some_and(|t| t.uri == uri) {
                        i.state.liked = Some(saved);
                    }
                });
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
                let n = tracks.len();
                self.update(|i| i.queue.enqueue(tracks));
                self.notice(NoticeLevel::Info, format!("+ в очередь: {n}"));
                Response::Ok
            }
            EnqueueUri { uri } => {
                let uri =
                    normalize_uri(&uri).ok_or_else(|| anyhow!("не похоже на ссылку Spotify"))?;
                let (title, tracks) = self.resolve(&uri).await?;
                let n = tracks.len();
                self.update(|i| i.queue.enqueue(tracks));
                self.notice(NoticeLevel::Info, format!("+ в очередь: {title} ({n})"));
                Response::Ok
            }
            JumpTo { index } => {
                let mut g = self.inner.lock().unwrap();
                if let Some(t) = g.queue.jump_to(index) {
                    self.load_locked(&mut g, t, 0);
                }
                Response::Ok
            }
            ClearQueue => {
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
                let (uri, current_liked) = {
                    let g = self.inner.lock().unwrap();
                    match uri {
                        Some(u) => (u, None),
                        None => {
                            let t = g
                                .state
                                .track
                                .as_ref()
                                .ok_or_else(|| anyhow!("ничего не играет"))?;
                            (t.uri.clone(), g.state.liked)
                        }
                    }
                };
                let target = match on.or(current_liked.map(|l| !l)) {
                    Some(v) => v,
                    None => !web.is_saved(&uri).await?,
                };
                web.set_saved(&uri, target).await?;
                self.update(|i| {
                    if i.state.track.as_ref().is_some_and(|t| t.uri == uri) {
                        i.state.liked = Some(target);
                    }
                });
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
                let track = self.inner.lock().unwrap().state.track.clone();
                let Some(track) = track else {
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
        if let Some(p) = self.player() {
            p.stop();
        }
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
