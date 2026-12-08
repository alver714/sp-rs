//! Полноэкранный плеер: библиотека слева, список в центре, обложка и текст справа,
//! плеер и строка ввода внизу. Печать — поиск, `/` — команды.

pub mod bigtext;
pub mod cover;
pub mod input;
pub mod term;
pub mod theme;
mod view;
pub mod viz;

#[cfg(test)]
mod snapshot;

use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt;
use ratatui::crossterm::event::{
    Event as TermEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use sp_proto::client::Client;
use sp_proto::{
    Collection, CollectionKind, Conn, Event, Lyrics, NoticeLevel, PlayerState, Request, Response,
    SearchResults, Track, normalize_uri,
};
use tokio::sync::mpsc;

use cover::CoverCache;
use input::Input;
use term::Tui;
use theme::Theme;
use viz::{Viz, VizMode};

pub const LIKED_URI: &str = "spotify:collection:tracks";
pub const LIKED_TITLE: &str = "Любимые треки";

pub struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "liked",
        args: "",
        help: "любимые треки",
    },
    Command {
        name: "playlists",
        args: "",
        help: "мои плейлисты",
    },
    Command {
        name: "queue",
        args: "",
        help: "очередь",
    },
    Command {
        name: "lyrics",
        args: "",
        help: "текст песни  ^T",
    },
    Command {
        name: "viz",
        args: "",
        help: "полноэкранный визуализатор  ^V",
    },
    Command {
        name: "seek",
        args: "<1:23 | +30 | -10 | 50%>",
        help: "перемотать: время, сдвиг или процент",
    },
    Command {
        name: "vocals",
        args: "[0-100]",
        help: "караоке без голоса: сколько голоса оставить (v в караоке)",
    },
    Command {
        name: "karaoke",
        args: "",
        help: "караоке: крупный текст с заливкой",
    },
    Command {
        name: "devices",
        args: "",
        help: "мои устройства Spotify: перенести музыку",
    },
    Command {
        name: "eq",
        args: "[пресет | 5 чисел дБ]",
        help: "эквалайзер: bass, vocal, treble, loudness, flat…",
    },
    Command {
        name: "play",
        args: "<ссылка|запрос>",
        help: "играть ссылку или первый найденный трек",
    },
    Command {
        name: "vol",
        args: "<0-100>",
        help: "громкость",
    },
    Command {
        name: "shuffle",
        args: "",
        help: "перемешивание  ^S",
    },
    Command {
        name: "repeat",
        args: "",
        help: "повтор: выкл → всё → трек  ^R",
    },
    Command {
        name: "like",
        args: "",
        help: "лайк текущего трека  ^L",
    },
    Command {
        name: "clear",
        args: "",
        help: "очистить очередь",
    },
    Command {
        name: "status",
        args: "",
        help: "что сейчас играет",
    },
    Command {
        name: "login",
        args: "",
        help: "войти в Spotify / подключить Web API",
    },
    Command {
        name: "help",
        args: "",
        help: "клавиши и команды",
    },
    Command {
        name: "quit",
        args: "",
        help: "закрыть (музыка продолжит играть)",
    },
    Command {
        name: "stop",
        args: "",
        help: "выключить музыку и демон",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibItem {
    Liked,
    Queue,
    Devices,
    Playlist(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Cmd(usize),
    Lib(LibItem),
    ListTrack(usize),
    ListColl(usize),
    QueueTrack(usize),
    /// Совпадение в открытом списке (при поиске).
    LocalTrack(usize),
    /// Совпадение в любимых (при поиске).
    LikedTrack(usize),
    SearchTrack(usize),
    SearchColl(CollectionKind, usize),
    Link(String),
    Device(usize),
}

pub enum Row {
    Header(String),
    Item(Item),
    Note(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Tracks,
    Collections,
    Queue,
    Lyrics,
    Help,
    Eq,
    Devices,
}

pub struct ListView {
    pub title: String,
    pub kind: ViewKind,
    pub uri: Option<String>,
    pub tracks: Vec<Track>,
    pub colls: Vec<Collection>,
    pub devices: Vec<sp_proto::Device>,
    pub loading: bool,
    pub error: Option<String>,
    pub sel: usize,
    pub scroll: usize,
    pub seq: u64,
    /// Открыт из поиска: Esc вернёт этот запрос в строку.
    back_search: Option<String>,
}

impl ListView {
    pub fn new(title: impl Into<String>, kind: ViewKind) -> Self {
        Self {
            title: title.into(),
            kind,
            uri: None,
            tracks: vec![],
            colls: vec![],
            devices: vec![],
            loading: false,
            error: None,
            sel: 0,
            scroll: 0,
            seq: 0,
            back_search: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Library,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightPane {
    Queue,
    Lyrics,
}

#[derive(Default)]
pub struct SearchState {
    pub requested: String,
    pub due: Option<Instant>,
    pub loading: bool,
    pub results: Option<(String, SearchResults)>,
    pub error: Option<String>,
    pub sel: usize,
    pub scroll: usize,
}

pub enum LyricsState {
    Off,
    Loading(String),
    Ready(String, Option<Lyrics>),
}

/// Что выяснилось при последней отрисовке (нужно обработчику клавиш).
#[derive(Default, Clone, Copy)]
pub struct LayoutInfo {
    pub show_library: bool,
    pub show_right: bool,
    pub list_height: u16,
    pub big_cover: Option<(u16, u16)>,
    pub small_cover: Option<(u16, u16)>,
    /// Полоса прогресса: x, y, ширина — для мыши.
    pub progress: Option<(u16, u16, u16)>,
    /// Область плеера: колёсико над ней перематывает.
    pub player: Option<ratatui::layout::Rect>,
    /// Область библиотеки: колёсико над ней листает библиотеку.
    pub library: Option<ratatui::layout::Rect>,
}

/// Перемотка, которая ещё не отправлена: клавиши копят шаги, мышь тянет ползунок.
#[derive(Debug, Clone, Copy)]
pub struct PendingSeek {
    pub target: u32,
    last: Instant,
    streak: u32,
    pub dragging: bool,
}

/// Шаг перемотки растёт, пока клавишу держат: 5 с → 10 → 20 → 30 → 60.
pub fn seek_step_ms(streak: u32) -> i64 {
    match streak {
        0..=2 => 5_000,
        3..=5 => 10_000,
        6..=9 => 20_000,
        10..=14 => 30_000,
        _ => 60_000,
    }
}

/// Разбирает `/seek`: `1:23`, `83`, `+30`, `-1:00`, `50%`. Возвращает абсолютную позицию.
pub fn parse_seek_arg(arg: &str, pos: u32, dur: u32) -> Option<u32> {
    let a = arg.trim();
    if let Some(p) = a.strip_suffix('%') {
        let p: f64 = p.trim().parse().ok()?;
        return Some((dur as f64 * p.clamp(0.0, 100.0) / 100.0) as u32);
    }
    let (sign, body) = match a.chars().next()? {
        '+' => (1i64, &a[1..]),
        '-' => (-1, &a[1..]),
        _ => (0, a),
    };
    let ms: i64 = match body.split_once(':') {
        Some((m, s)) => (m.trim().parse::<i64>().ok()? * 60 + s.trim().parse::<i64>().ok()?) * 1000,
        None => (body.trim().parse::<f64>().ok()? * 1000.0) as i64,
    };
    let target = if sign == 0 {
        ms
    } else {
        pos as i64 + sign * ms
    };
    Some(target.clamp(0, dur.saturating_sub(500) as i64) as u32)
}

enum Msg {
    Search(String, Result<SearchResults, String>),
    List(u64, Result<Response, String>),
    Liked(Result<Vec<Track>, String>),
    Playlists(Result<Vec<Collection>, String>),
    Cover(String, u16, u16, Option<cover::Cover>),
    Lyrics(String, Option<Lyrics>),
    Error(String),
}

#[derive(PartialEq)]
enum Action {
    None,
    Quit,
    Login,
}

pub struct App {
    client: Client,
    pub st: PlayerState,
    pub spectrum: Vec<u8>,
    last_spectrum: Instant,
    pub input: Input,
    pub cmd_sel: usize,
    pub focus: Focus,
    pub stack: Vec<ListView>,
    pub liked: Option<Vec<Track>>,
    pub playlists: Option<Vec<Collection>>,
    pub playlists_error: Option<String>,
    pub lib_sel: usize,
    pub lib_scroll: usize,
    pub right: RightPane,
    pub theme: Theme,
    pub covers: CoverCache,
    http: reqwest::Client,
    pub lyrics: LyricsState,
    pub search: SearchState,
    pub flash: Option<(String, NoticeLevel, Instant)>,
    pub layout: LayoutInfo,
    devices_at: Instant,
    tx: mpsc::UnboundedSender<Msg>,
    seq: u64,
    pub started: Instant,
    library_requested: bool,
    stop_daemon: bool,
    pub viz: Option<Viz>,
    viz_mode: VizMode,
    /// Шрифт для крупного текста караоке (`None` — ещё не загружали).
    pub bigfont: Option<Option<bigtext::BigFont>>,
    /// Последнее «сколько убрать», чтобы `v` возвращал его.
    last_vocal_cut: u8,
    pub seek: Option<PendingSeek>,
    /// Время последнего клика — для двойного клика.
    last_click: Option<(Instant, u16, u16)>,
    pub eq_band: usize,
}

fn matches(needles: &[String], hay: &str) -> bool {
    let hay = hay.to_lowercase();
    needles.iter().all(|n| hay.contains(n.as_str()))
}

fn track_hay(t: &Track) -> String {
    format!("{} {} {}", t.name, t.artists_joined(), t.album)
}

impl App {
    fn new(client: Client, tx: mpsc::UnboundedSender<Msg>) -> Self {
        Self {
            client,
            st: PlayerState::default(),
            spectrum: vec![],
            last_spectrum: Instant::now(),
            input: Input::default(),
            cmd_sel: 0,
            focus: Focus::List,
            stack: vec![],
            liked: None,
            playlists: None,
            playlists_error: None,
            lib_sel: 0,
            lib_scroll: 0,
            right: RightPane::Queue,
            theme: Theme::new(),
            covers: CoverCache::default(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            lyrics: LyricsState::Off,
            search: SearchState::default(),
            flash: None,
            layout: LayoutInfo::default(),
            devices_at: Instant::now(),
            tx,
            seq: 0,
            started: Instant::now(),
            library_requested: false,
            stop_daemon: false,
            viz: None,
            viz_mode: VizMode::Bars,
            bigfont: None,
            last_vocal_cut: 100,
            seek: None,
            last_click: None,
            eq_band: 0,
        }
    }

    fn flash(&mut self, level: NoticeLevel, text: impl Into<String>) {
        self.flash = Some((text.into(), level, Instant::now()));
    }

    fn req(&self, r: Request) {
        let c = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = c.request(r).await {
                let _ = tx.send(Msg::Error(format!("{e:#}")));
            }
        });
    }

    pub fn cmd_open(&self) -> bool {
        self.input.text().starts_with('/')
    }

    pub fn searching(&self) -> bool {
        !self.input.is_empty() && !self.cmd_open()
    }

    pub fn lyrics_visible(&self) -> bool {
        (self.layout.show_right && self.right == RightPane::Lyrics)
            || self.viz.as_ref().is_some_and(|v| v.mode.wants_lyrics())
            || self
                .stack
                .last()
                .is_some_and(|v| v.kind == ViewKind::Lyrics)
    }

    // ---------- загрузка ----------

    /// Библиотека: любимые и плейлисты. Один раз, когда есть Web API.
    fn ensure_library(&mut self) {
        if self.library_requested || !self.st.web_api {
            return;
        }
        self.library_requested = true;
        if self.stack.is_empty() {
            let mut v = ListView::new(LIKED_TITLE, ViewKind::Tracks);
            v.uri = Some(LIKED_URI.into());
            v.loading = true;
            self.stack.push(v);
        }
        let c = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = match c.request(Request::Liked).await {
                Ok(Response::Tracks { tracks, .. }) => Ok(tracks),
                Ok(_) => Err("неожиданный ответ".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Liked(r));
        });
        let c = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = match c.request(Request::Playlists).await {
                Ok(Response::Collections(list)) => Ok(list),
                Ok(_) => Err("неожиданный ответ".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Playlists(r));
        });
    }

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::State(s) => {
                let changed =
                    self.st.track.as_ref().map(|t| &t.uri) != s.track.as_ref().map(|t| &t.uri);
                self.st = *s;
                self.ensure_library();
                if changed && self.lyrics_visible() {
                    self.request_lyrics();
                }
            }
            Event::Spectrum(b) => {
                if let Some(v) = self.viz.as_mut() {
                    v.on_spectrum(&b);
                }
                self.spectrum = b;
                self.last_spectrum = Instant::now();
            }
            Event::Wave(w) => {
                if let Some(v) = self.viz.as_mut() {
                    v.on_wave(w);
                }
            }
            Event::TrackStarted(_) => {}
            Event::Notice { level, text } => self.flash(level, text),
        }
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Search(q, r) => {
                if q != self.search.requested {
                    return;
                }
                self.search.loading = false;
                match r {
                    Ok(res) => {
                        self.search.results = Some((q, res));
                        self.search.error = None;
                    }
                    Err(e) => self.search.error = Some(e),
                }
            }
            Msg::List(seq, r) => {
                let Some(v) = self.stack.iter_mut().find(|v| v.seq == seq) else {
                    return;
                };
                v.loading = false;
                match r {
                    Ok(Response::Tracks { title, tracks }) => {
                        if v.title.is_empty() {
                            v.title = title;
                        }
                        v.tracks = tracks;
                    }
                    Ok(Response::Collections(colls)) => v.colls = colls,
                    Ok(Response::Devices(d)) => v.devices = d,
                    Ok(_) => {}
                    Err(e) => v.error = Some(e),
                }
            }
            Msg::Liked(r) => match r {
                Ok(tracks) => {
                    for v in self
                        .stack
                        .iter_mut()
                        .filter(|v| v.uri.as_deref() == Some(LIKED_URI))
                    {
                        v.tracks = tracks.clone();
                        v.loading = false;
                    }
                    self.liked = Some(tracks);
                }
                Err(e) => {
                    for v in self
                        .stack
                        .iter_mut()
                        .filter(|v| v.uri.as_deref() == Some(LIKED_URI))
                    {
                        v.loading = false;
                        v.error = Some(e.clone());
                    }
                }
            },
            Msg::Playlists(r) => match r {
                Ok(list) => self.playlists = Some(list),
                Err(e) => self.playlists_error = Some(e),
            },
            Msg::Cover(url, c, r, cover) => self.covers.put(url, c, r, cover),
            Msg::Lyrics(uri, l) => {
                let current = self.st.track.as_ref().is_some_and(|t| t.uri == uri);
                if current {
                    self.lyrics = LyricsState::Ready(uri, l);
                }
            }
            Msg::Error(e) => self.flash(NoticeLevel::Error, e),
        }
    }

    fn want_cover(&mut self, url: Option<String>, size: Option<(u16, u16)>) -> Option<theme::Rgb> {
        let (url, (cols, rows)) = (url?, size?);
        match self.covers.get(&url, cols, rows) {
            Some(Some(c)) => Some(c.accent),
            Some(None) => None,
            None => {
                self.covers.mark_pending(&url, cols, rows);
                let http = self.http.clone();
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let c = cover::fetch(&http, &url, cols, rows).await;
                    let _ = tx.send(Msg::Cover(url, cols, rows, c));
                });
                None
            }
        }
    }

    /// Перед отрисовкой: обложки, акцент, протухшие сообщения, отложенный поиск.
    fn prepare(&mut self) {
        if let Some((_, _, at)) = &self.flash {
            if at.elapsed() > Duration::from_secs(4) {
                self.flash = None;
            }
        }
        if self.last_spectrum.elapsed() > Duration::from_millis(400) {
            if let Some(v) = self.viz.as_mut() {
                v.on_silence();
            }
        }
        if self.last_spectrum.elapsed() > Duration::from_millis(400) && !self.spectrum.is_empty() {
            for v in self.spectrum.iter_mut() {
                *v = (*v as f32 * 0.8) as u8;
            }
            if self.spectrum.iter().all(|v| *v == 0) {
                self.spectrum.clear();
            }
        }
        let (big_url, small_url) = match &self.st.track {
            Some(t) => (
                t.cover.clone().or(t.cover_small.clone()),
                t.cover_small.clone().or(t.cover.clone()),
            ),
            None => (None, None),
        };
        if self.st.track.is_none() {
            self.theme.accent = theme::SPOTIFY_GREEN;
        }
        let big = self.layout.big_cover;
        // если обложка нигде не видна (визуализатор), всё равно берём из неё цвет
        let small = self.layout.small_cover.or(big.is_none().then_some((8, 4)));
        let a1 = self.want_cover(big_url, big);
        let a2 = self.want_cover(small_url, small);
        if let Some(a) = a1.or(a2) {
            self.theme.accent = a;
        }
        // клавиши отпустили — отправляем перемотку одним запросом
        if self
            .seek
            .is_some_and(|p| !p.dragging && p.last.elapsed() > Duration::from_millis(280))
        {
            self.commit_seek();
        }
        // список устройств обновляется сам, пока открыт
        if self.devices_at.elapsed() > Duration::from_secs(5) {
            if let Some(v) = self
                .stack
                .last()
                .filter(|v| v.kind == ViewKind::Devices && !v.loading)
            {
                let seq = v.seq;
                self.devices_at = Instant::now();
                let c = self.client.clone();
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    if let Ok(r) = c.request(Request::Devices).await {
                        let _ = tx.send(Msg::List(seq, Ok(r)));
                    }
                });
            }
        }
        if let Some(due) = self.search.due {
            if Instant::now() >= due {
                self.search.due = None;
                self.launch_search();
            }
        }
    }

    // ---------- поиск, списки, тексты ----------

    fn launch_search(&mut self) {
        let q = self.input.text().trim().to_string();
        if q.chars().count() < 2 || !self.st.web_api {
            return;
        }
        if q == self.search.requested && self.search.results.is_some() {
            return;
        }
        self.search.requested = q.clone();
        self.search.loading = true;
        self.search.error = None;
        let c = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = match c.request(Request::Search { query: q.clone() }).await {
                Ok(Response::Search(res)) => Ok(res),
                Ok(_) => Err("неожиданный ответ".into()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Search(q, r));
        });
    }

    /// Открывает список. `replace` — заменить всю навигацию (переход из библиотеки).
    fn open_view(&mut self, mut v: ListView, req: Option<Request>, replace: bool) {
        self.seq += 1;
        v.seq = self.seq;
        if self.searching() {
            v.back_search = Some(self.input.text().to_string());
        }
        self.input.clear();
        if let Some(req) = req {
            v.loading = true;
            let c = self.client.clone();
            let tx = self.tx.clone();
            let seq = v.seq;
            tokio::spawn(async move {
                let r = c.request(req).await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::List(seq, r));
            });
        }
        if replace {
            self.stack.clear();
        }
        self.stack.push(v);
        self.focus = Focus::List;
    }

    fn open_devices(&mut self, replace: bool) {
        self.devices_at = Instant::now();
        self.open_view(
            ListView::new("Устройства", ViewKind::Devices),
            Some(Request::Devices),
            replace,
        );
    }

    fn open_liked(&mut self, replace: bool) {
        let mut v = ListView::new(LIKED_TITLE, ViewKind::Tracks);
        v.uri = Some(LIKED_URI.into());
        match &self.liked {
            Some(t) => {
                v.tracks = t.clone();
                self.open_view(v, None, replace);
            }
            None => self.open_view(v, Some(Request::Liked), replace),
        }
    }

    fn open_collection(&mut self, c: &Collection, replace: bool) {
        if c.uri == LIKED_URI {
            return self.open_liked(replace);
        }
        let title = match c.kind {
            CollectionKind::Artist => format!("{} · популярное", c.name),
            _ => c.name.clone(),
        };
        let mut v = ListView::new(title, ViewKind::Tracks);
        v.uri = Some(c.uri.clone());
        self.open_view(v, Some(Request::Tracks { uri: c.uri.clone() }), replace);
    }

    fn go_back(&mut self) {
        if self.stack.len() <= 1 {
            if self.layout.show_library {
                self.focus = Focus::Library;
            }
            return;
        }
        if let Some(v) = self.stack.pop() {
            if let Some(q) = v.back_search {
                self.input.set(q);
            }
        }
    }

    fn request_lyrics(&mut self) {
        let Some(t) = &self.st.track else {
            self.lyrics = LyricsState::Ready(String::new(), None);
            return;
        };
        let uri = t.uri.clone();
        if matches!(&self.lyrics, LyricsState::Loading(u) | LyricsState::Ready(u, _) if *u == uri) {
            return;
        }
        self.lyrics = LyricsState::Loading(uri.clone());
        let c = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let l = match c.request(Request::Lyrics).await {
                Ok(Response::Lyrics(l)) => l,
                _ => None,
            };
            let _ = tx.send(Msg::Lyrics(uri, l));
        });
    }

    fn toggle_lyrics(&mut self) {
        if self.layout.show_right {
            self.right = match self.right {
                RightPane::Queue => RightPane::Lyrics,
                RightPane::Lyrics => RightPane::Queue,
            };
        } else if self
            .stack
            .last()
            .is_some_and(|v| v.kind == ViewKind::Lyrics)
        {
            self.stack.pop();
        } else {
            self.open_view(ListView::new("Текст песни", ViewKind::Lyrics), None, false);
        }
        if self.lyrics_visible() {
            self.request_lyrics();
        }
    }

    // ---------- строки ----------

    pub fn lib_rows(&self) -> Vec<Row> {
        let mut rows = vec![
            Row::Item(Item::Lib(LibItem::Liked)),
            Row::Item(Item::Lib(LibItem::Queue)),
            Row::Item(Item::Lib(LibItem::Devices)),
            Row::Header("Плейлисты".into()),
        ];
        match (&self.playlists, &self.playlists_error) {
            (Some(list), _) if list.is_empty() => rows.push(Row::Note("нет плейлистов".into())),
            (Some(list), _) => {
                rows.extend((0..list.len()).map(|i| Row::Item(Item::Lib(LibItem::Playlist(i)))))
            }
            (None, Some(e)) => rows.push(Row::Note(e.clone())),
            (None, None) if !self.st.web_api => {
                rows.push(Row::Note("нужен Client ID: /login".into()))
            }
            (None, None) => rows.push(Row::Note("загружаю…".into())),
        }
        rows
    }

    pub fn cmd_rows(&self) -> Vec<Row> {
        let text = self.input.text();
        let word = text
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let has_space = text.contains(' ');
        COMMANDS
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                if has_space {
                    c.name == word
                } else {
                    c.name.starts_with(word)
                }
            })
            .map(|(i, _)| Row::Item(Item::Cmd(i)))
            .collect()
    }

    pub fn center_rows(&self) -> Vec<Row> {
        if self.searching() {
            return self.search_rows();
        }
        let Some(v) = self.stack.last() else {
            let msg = match &self.st.conn {
                Conn::NeedLogin => "нужно войти: /login",
                _ if !self.st.web_api => "поиск и библиотека выключены — нужен Client ID: /login",
                _ => "начни печатать, чтобы искать",
            };
            return vec![Row::Note(msg.into())];
        };
        if v.loading {
            return vec![Row::Note("загружаю…".into())];
        }
        if let Some(e) = &v.error {
            return vec![Row::Note(e.clone())];
        }
        let rows: Vec<Row> = match v.kind {
            ViewKind::Tracks => (0..v.tracks.len())
                .map(|i| Row::Item(Item::ListTrack(i)))
                .collect(),
            ViewKind::Collections => (0..v.colls.len())
                .map(|i| Row::Item(Item::ListColl(i)))
                .collect(),
            ViewKind::Queue => (0..self.st.up_next.len())
                .map(|i| Row::Item(Item::QueueTrack(i)))
                .collect(),
            ViewKind::Devices => (0..v.devices.len())
                .map(|i| Row::Item(Item::Device(i)))
                .collect(),
            ViewKind::Lyrics | ViewKind::Help | ViewKind::Eq => vec![],
        };
        if rows.is_empty() && v.kind == ViewKind::Devices {
            return vec![Row::Note(
                "устройств не видно — открой Spotify на телефоне, колонке или ТВ".into(),
            )];
        }
        if rows.is_empty()
            && matches!(
                v.kind,
                ViewKind::Tracks | ViewKind::Collections | ViewKind::Queue
            )
        {
            return vec![Row::Note("пусто".into())];
        }
        rows
    }

    fn search_rows(&self) -> Vec<Row> {
        let text = self.input.text();
        if let Some(uri) = normalize_uri(text) {
            return vec![Row::Header("Ссылка".into()), Row::Item(Item::Link(uri))];
        }
        let needles: Vec<String> = text
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let mut rows = vec![];

        // мгновенно: открытый список и любимые
        let current = self.stack.last().filter(|v| v.kind == ViewKind::Tracks);
        let current_is_liked = current.is_some_and(|v| v.uri.as_deref() == Some(LIKED_URI));
        if let Some(v) = current.filter(|_| !current_is_liked) {
            let hits: Vec<usize> = (0..v.tracks.len())
                .filter(|&i| matches(&needles, &track_hay(&v.tracks[i])))
                .take(6)
                .collect();
            if !hits.is_empty() {
                rows.push(Row::Header(format!("В «{}»", v.title)));
                rows.extend(hits.into_iter().map(|i| Row::Item(Item::LocalTrack(i))));
            }
        }
        if let Some(liked) = &self.liked {
            let hits: Vec<usize> = (0..liked.len())
                .filter(|&i| matches(&needles, &track_hay(&liked[i])))
                .take(6)
                .collect();
            if !hits.is_empty() {
                rows.push(Row::Header("Из любимых".into()));
                rows.extend(hits.into_iter().map(|i| Row::Item(Item::LikedTrack(i))));
            }
        }

        if !self.st.web_api {
            rows.push(Row::Note(
                "поиск в Spotify выключен — нужен Client ID: /login".into(),
            ));
            return rows;
        }
        if let Some(e) = &self.search.error {
            rows.push(Row::Note(e.clone()));
            return rows;
        }
        match &self.search.results {
            Some((_, res)) => {
                if !res.tracks.is_empty() {
                    rows.push(Row::Header("Треки".into()));
                    rows.extend((0..res.tracks.len()).map(|i| Row::Item(Item::SearchTrack(i))));
                }
                for (title, kind, list) in [
                    ("Альбомы", CollectionKind::Album, &res.albums),
                    ("Артисты", CollectionKind::Artist, &res.artists),
                    ("Плейлисты", CollectionKind::Playlist, &res.playlists),
                ] {
                    if !list.is_empty() {
                        rows.push(Row::Header(title.into()));
                        rows.extend((0..list.len()).map(|i| Row::Item(Item::SearchColl(kind, i))));
                    }
                }
                if rows.is_empty() {
                    rows.push(Row::Note("ничего не нашлось".into()));
                }
            }
            None if text.trim().chars().count() < 2 => {}
            None => rows.push(Row::Note("ищу в Spotify…".into())),
        }
        rows
    }

    fn items_of(rows: Vec<Row>) -> Vec<Item> {
        rows.into_iter()
            .filter_map(|r| if let Row::Item(i) = r { Some(i) } else { None })
            .collect()
    }

    pub fn center_sel(&self) -> usize {
        if self.searching() {
            self.search.sel
        } else {
            self.stack.last().map_or(0, |v| v.sel)
        }
    }

    fn set_center_sel(&mut self, s: usize) {
        if self.searching() {
            self.search.sel = s;
        } else if let Some(v) = self.stack.last_mut() {
            v.sel = s;
        }
    }

    /// Выбранный элемент: в командах, в центре или в библиотеке.
    fn selected(&self) -> Option<Item> {
        if self.cmd_open() {
            return Self::items_of(self.cmd_rows())
                .into_iter()
                .nth(self.cmd_sel);
        }
        if self.focus == Focus::Library && !self.searching() {
            return Self::items_of(self.lib_rows())
                .into_iter()
                .nth(self.lib_sel);
        }
        Self::items_of(self.center_rows())
            .into_iter()
            .nth(self.center_sel())
    }

    fn move_sel(&mut self, delta: i32) {
        let (n, cur) = if self.cmd_open() {
            (Self::items_of(self.cmd_rows()).len(), self.cmd_sel)
        } else if self.focus == Focus::Library && !self.searching() {
            (Self::items_of(self.lib_rows()).len(), self.lib_sel)
        } else {
            (Self::items_of(self.center_rows()).len(), self.center_sel())
        };
        if n == 0 {
            return;
        }
        let next = (cur.min(n - 1) as i32 + delta).clamp(0, n as i32 - 1) as usize;
        if self.cmd_open() {
            self.cmd_sel = next;
        } else if self.focus == Focus::Library && !self.searching() {
            self.lib_sel = next;
        } else {
            self.set_center_sel(next);
        }
    }

    pub fn view(&self) -> Option<&ListView> {
        self.stack.last()
    }

    pub fn search_track(&self, i: usize) -> Option<&Track> {
        self.search.results.as_ref()?.1.tracks.get(i)
    }

    pub fn search_coll(&self, kind: CollectionKind, i: usize) -> Option<&Collection> {
        let r = &self.search.results.as_ref()?.1;
        match kind {
            CollectionKind::Album => r.albums.get(i),
            CollectionKind::Artist => r.artists.get(i),
            CollectionKind::Playlist => r.playlists.get(i),
            CollectionKind::Liked => None,
        }
    }

    /// Трек, на который указывает элемент.
    pub fn item_track(&self, item: &Item) -> Option<&Track> {
        match item {
            Item::ListTrack(i) | Item::LocalTrack(i) => self.view()?.tracks.get(*i),
            Item::QueueTrack(i) => self.st.up_next.get(*i),
            Item::LikedTrack(i) => self.liked.as_ref()?.get(*i),
            Item::SearchTrack(i) => self.search_track(*i),
            _ => None,
        }
    }

    /// Коллекция, на которую указывает элемент (или альбом трека).
    pub fn item_coll(&self, item: &Item) -> Option<Collection> {
        match item {
            Item::ListColl(i) => self.view()?.colls.get(*i).cloned(),
            Item::SearchColl(k, i) => self.search_coll(*k, *i).cloned(),
            Item::Lib(LibItem::Playlist(i)) => self.playlists.as_ref()?.get(*i).cloned(),
            Item::Lib(LibItem::Liked) => Some(Collection {
                uri: LIKED_URI.into(),
                kind: CollectionKind::Liked,
                name: LIKED_TITLE.into(),
                subtitle: String::new(),
                cover: None,
                total: None,
            }),
            _ => {
                let t = self.item_track(item)?;
                Some(Collection {
                    uri: t.album_uri.clone()?,
                    kind: CollectionKind::Album,
                    name: t.album.clone(),
                    subtitle: t.artists_joined(),
                    cover: None,
                    total: None,
                })
            }
        }
    }

    // ---------- действия ----------

    /// Enter: трек — играть, коллекция — открыть.
    fn activate(&mut self) -> Action {
        if self.cmd_open() {
            return self.activate_cmd();
        }
        let Some(item) = self.selected() else {
            return Action::None;
        };
        match &item {
            Item::Lib(LibItem::Queue) => {
                self.open_view(ListView::new("Очередь", ViewKind::Queue), None, true);
            }
            Item::Lib(LibItem::Devices) => self.open_devices(true),
            Item::Device(i) => {
                if let Some(d) = self.view().and_then(|v| v.devices.get(*i)).cloned() {
                    self.flash(NoticeLevel::Info, format!("переношу на «{}»…", d.name));
                    self.req(Request::Transfer { device_id: d.id });
                    self.devices_at = Instant::now() - Duration::from_millis(3500);
                }
            }
            Item::Lib(_) | Item::ListColl(_) | Item::SearchColl(..) => {
                let replace = matches!(item, Item::Lib(_));
                if let Some(c) = self.item_coll(&item) {
                    self.open_collection(&c, replace);
                }
            }
            Item::ListTrack(i) | Item::LocalTrack(i) => {
                if let Some(v) = self.view() {
                    let req = Request::PlayTracks {
                        tracks: v.tracks.clone(),
                        index: *i,
                        context: Some(v.title.clone()),
                    };
                    self.req(req);
                }
                self.input.clear();
            }
            Item::LikedTrack(i) => {
                if let Some(liked) = &self.liked {
                    self.req(Request::PlayTracks {
                        tracks: liked.clone(),
                        index: *i,
                        context: Some(LIKED_TITLE.into()),
                    });
                }
                self.input.clear();
            }
            Item::SearchTrack(i) => {
                if let Some(t) = self.search_track(*i).cloned() {
                    self.req(Request::PlayTracks {
                        tracks: vec![t],
                        index: 0,
                        context: None,
                    });
                }
                self.input.clear();
            }
            Item::QueueTrack(i) => self.req(Request::JumpTo { index: *i }),
            Item::Link(uri) => {
                self.req(Request::Play { uri: uri.clone() });
                self.input.clear();
            }
            Item::Cmd(_) => {}
        }
        Action::None
    }

    fn activate_cmd(&mut self) -> Action {
        let item = self.selected();
        let typed = self.input.text().trim_start_matches('/').to_string();
        let Some(Item::Cmd(i)) = item else {
            let line = self.input.text().to_string();
            return self.run_command(&line);
        };
        let cmd = &COMMANDS[i];
        let has_args = typed
            .split_once(' ')
            .is_some_and(|(_, a)| !a.trim().is_empty());
        // аргументы в [скобках] необязательны — команда работает и без них
        if !cmd.args.is_empty() && !cmd.args.starts_with('[') && !has_args {
            self.input.set(format!("/{} ", cmd.name));
            return Action::None;
        }
        let line = if has_args {
            format!("/{typed}")
        } else {
            format!("/{}", cmd.name)
        };
        self.run_command(&line)
    }

    /// Tab: в очередь (в командах — дополнить).
    fn enqueue_selected(&mut self) {
        if self.cmd_open() {
            if let Some(Item::Cmd(i)) = self.selected() {
                let cmd = &COMMANDS[i];
                let sp = if cmd.args.is_empty() { "" } else { " " };
                self.input.set(format!("/{}{sp}", cmd.name));
            }
            return;
        }
        let Some(item) = self.selected() else { return };
        if let Some(t) = self.item_track(&item).cloned() {
            if !matches!(item, Item::QueueTrack(_)) {
                self.flash(NoticeLevel::Info, format!("+ в очередь: {}", t.name));
                self.req(Request::Enqueue { tracks: vec![t] });
            }
            return;
        }
        match &item {
            Item::Lib(LibItem::Liked) => {
                if let Some(l) = self.liked.clone() {
                    self.flash(NoticeLevel::Info, format!("+ в очередь: {LIKED_TITLE}"));
                    self.req(Request::Enqueue { tracks: l });
                }
            }
            Item::Link(uri) => self.req(Request::EnqueueUri { uri: uri.clone() }),
            _ => {
                if let Some(c) = self.item_coll(&item) {
                    self.req(Request::EnqueueUri { uri: c.uri });
                }
            }
        }
    }

    /// →: открыть альбом/плейлист/артиста (у трека — его альбом).
    fn open_selected(&mut self) {
        let Some(item) = self.selected() else { return };
        if let Item::Lib(LibItem::Queue) = item {
            self.open_view(ListView::new("Очередь", ViewKind::Queue), None, true);
            return;
        }
        if let Item::Lib(LibItem::Devices) = item {
            self.open_devices(true);
            return;
        }
        if let Some(c) = self.item_coll(&item) {
            let replace = matches!(item, Item::Lib(_));
            self.open_collection(&c, replace);
        }
    }

    // ---------- команды ----------

    fn run_command(&mut self, line: &str) -> Action {
        let line = line.trim().trim_start_matches('/');
        let (cmd, arg) = line
            .split_once(' ')
            .map(|(c, a)| (c, a.trim()))
            .unwrap_or((line, ""));
        self.input.clear();
        self.cmd_sel = 0;
        match cmd {
            "liked" | "l" => self.open_liked(true),
            "playlists" | "pl" => {
                let mut v = ListView::new("Плейлисты", ViewKind::Collections);
                match &self.playlists {
                    Some(p) => {
                        v.colls = p.clone();
                        self.open_view(v, None, true);
                    }
                    None => self.open_view(v, Some(Request::Playlists), true),
                }
            }
            "devices" | "d" => self.open_devices(false),
            "queue" | "q" => self.open_view(ListView::new("Очередь", ViewKind::Queue), None, true),
            "lyrics" => self.toggle_lyrics(),
            "play" | "p" => {
                if arg.is_empty() {
                    self.req(Request::Resume);
                } else if let Some(uri) = normalize_uri(arg) {
                    self.req(Request::Play { uri });
                } else {
                    let c = self.client.clone();
                    let tx = self.tx.clone();
                    let q = arg.to_string();
                    tokio::spawn(async move {
                        if let Err(e) = crate::cli::play_query(&c, &q).await {
                            let _ = tx.send(Msg::Error(format!("{e:#}")));
                        }
                    });
                }
            }
            "vol" | "volume" | "v" => match arg.trim_end_matches('%').parse::<i16>() {
                Ok(v) if arg.starts_with('+') || arg.starts_with('-') => {
                    self.req(Request::VolumeBy { delta: v })
                }
                Ok(v) => self.req(Request::Volume {
                    level: v.clamp(0, 100) as u8,
                }),
                Err(_) => self.flash(NoticeLevel::Info, format!("громкость {}%", self.st.volume)),
            },
            "shuffle" => self.req(Request::Shuffle { on: None }),
            "repeat" => self.req(Request::Repeat { mode: None }),
            "like" => self.req(Request::Like {
                uri: None,
                on: None,
            }),
            "clear" => {
                self.req(Request::ClearQueue);
                self.flash(NoticeLevel::Info, "очередь очищена");
            }
            "status" => {
                let s = view::status_text(&self.st);
                self.flash(NoticeLevel::Info, s);
            }
            "viz" => self.toggle_viz(),
            "seek" | "s" => self.seek_command(arg),
            "vocals" | "novocals" | "voice" => self.vocals_command(arg),
            "karaoke" | "k" => {
                self.viz_mode = VizMode::Karaoke;
                if self.viz.is_some() {
                    self.set_viz_mode(VizMode::Karaoke);
                } else {
                    self.toggle_viz();
                }
            }
            "eq" => self.eq_command(arg),
            "help" | "?" => self.open_view(
                ListView::new("Клавиши и команды", ViewKind::Help),
                None,
                false,
            ),
            "login" => return Action::Login,
            "quit" | "exit" => return Action::Quit,
            "stop" => {
                self.stop_daemon = true;
                return Action::Quit;
            }
            "" => {}
            other => self.flash(NoticeLevel::Warn, format!("нет такой команды: /{other}")),
        }
        Action::None
    }

    // ---------- визуализатор ----------

    fn toggle_viz(&mut self) {
        if let Some(v) = self.viz.take() {
            self.viz_mode = v.mode;
            self.layout.big_cover = None;
            self.req(Request::Subscribe {
                spectrum: true,
                wave: false,
            });
        } else {
            self.input.clear();
            self.viz = Some(Viz::new(self.viz_mode));
            self.req(Request::Subscribe {
                spectrum: true,
                wave: true,
            });
            if self.lyrics_visible() {
                self.request_lyrics();
            }
        }
    }

    fn set_viz_mode(&mut self, mode: VizMode) {
        if let Some(v) = self.viz.as_mut() {
            v.mode = mode;
        }
        self.viz_mode = mode;
        if self.lyrics_visible() {
            self.request_lyrics();
        }
    }

    /// Клавиши в визуализаторе. `None` — передать обычной обработке.
    fn on_viz_key(&mut self, k: KeyEvent, ctrl: bool) -> Option<Action> {
        let mode = self.viz.as_ref()?.mode;
        // ⇧ со стрелками — перемотка, как везде
        if k.modifiers.contains(KeyModifiers::SHIFT)
            && matches!(
                k.code,
                KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
            )
        {
            return None;
        }
        if ctrl {
            return match k.code {
                KeyCode::Char('v') | KeyCode::Char('c') => {
                    self.toggle_viz();
                    Some(Action::None)
                }
                _ => None,
            };
        }
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => self.toggle_viz(),
            KeyCode::Tab => self.set_viz_mode(mode.next()),
            KeyCode::BackTab => self.set_viz_mode(mode.prev()),
            KeyCode::Right if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.set_viz_mode(mode.next())
            }
            KeyCode::Left if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.set_viz_mode(mode.prev())
            }
            KeyCode::Char(c @ '1'..='7') => {
                self.set_viz_mode(viz::MODES[c as usize - '1' as usize])
            }
            KeyCode::Char(' ') => self.req(Request::Toggle),
            // караоке: v — убрать/вернуть голос, ↑↓ — сколько голоса оставить
            KeyCode::Char('v') if mode == VizMode::Karaoke => self.toggle_vocals(),
            KeyCode::Up if mode == VizMode::Karaoke => {
                self.set_voice_level(self.voice_level() + 10)
            }
            KeyCode::Down if mode == VizMode::Karaoke => {
                self.set_voice_level(self.voice_level().saturating_sub(10))
            }
            KeyCode::Char('+') | KeyCode::Char('=') | KeyCode::Up => {
                self.req(Request::VolumeBy { delta: 5 })
            }
            KeyCode::Char('-') | KeyCode::Down => self.req(Request::VolumeBy { delta: -5 }),
            KeyCode::Left | KeyCode::Right => return None,
            _ => {}
        }
        Some(Action::None)
    }

    // ---------- перемотка ----------

    /// Позиция для отображения: с учётом ещё не отправленной перемотки.
    pub fn display_pos(&self) -> u32 {
        self.seek
            .map_or_else(|| self.st.position_now(), |p| p.target)
    }

    fn duration(&self) -> u32 {
        self.st.track.as_ref().map_or(0, |t| t.duration_ms)
    }

    fn set_seek_target(&mut self, ms: i64, streak: u32, dragging: bool) {
        let dur = self.duration();
        if dur == 0 {
            return;
        }
        let target = ms.clamp(0, dur.saturating_sub(500) as i64) as u32;
        self.seek = Some(PendingSeek {
            target,
            last: Instant::now(),
            streak,
            dragging,
        });
    }

    /// ⇧← ⇧→: шаг с ускорением, пока клавишу держат.
    fn seek_step(&mut self, dir: i64) {
        let (base, streak) = match self.seek {
            Some(p) if p.last.elapsed() < Duration::from_millis(450) => (p.target, p.streak + 1),
            Some(p) => (p.target, 0),
            None => (self.st.position_now(), 0),
        };
        self.set_seek_target(base as i64 + dir * seek_step_ms(streak), streak, false);
    }

    fn commit_seek(&mut self) {
        if let Some(p) = self.seek.take() {
            self.req(Request::Seek { ms: p.target });
            self.st.position_ms = p.target;
            self.st.position_at = sp_proto::now_ms();
        }
    }

    /// ⇧↑ ⇧↓: на предыдущую/следующую строку текста; без текста — ±30 с.
    fn seek_line(&mut self, dir: i64) {
        let uri = self.st.track.as_ref().map(|t| t.uri.clone());
        let lines = match &self.lyrics {
            LyricsState::Ready(u, Some(l)) if Some(u) == uri.as_ref() && !l.synced.is_empty() => {
                l.synced.clone()
            }
            _ => {
                self.request_lyrics();
                let base = self.display_pos() as i64;
                self.set_seek_target(base + dir * 30_000, 0, false);
                return;
            }
        };
        let pos = self.display_pos();
        let cur = lines.iter().rposition(|l| l.ms <= pos + 300);
        let target = if dir < 0 {
            match cur {
                // далеко от начала строки — сначала в её начало
                Some(c) if pos.saturating_sub(lines[c].ms) > 2_000 => lines[c].ms,
                Some(c) if c > 0 => lines[c - 1].ms,
                _ => 0,
            }
        } else {
            match cur {
                Some(c) => match lines.get(c + 1) {
                    Some(n) => n.ms,
                    None => return,
                },
                None => lines[0].ms,
            }
        };
        // чуть раньше строки, чтобы не пропустить первое слово
        self.set_seek_target(target.saturating_sub(250) as i64, 0, false);
    }

    fn seek_command(&mut self, arg: &str) {
        let dur = self.duration();
        if dur == 0 {
            return self.flash(NoticeLevel::Warn, "ничего не играет");
        }
        match parse_seek_arg(arg, self.display_pos(), dur) {
            Some(ms) => {
                self.set_seek_target(ms as i64, 0, false);
                self.commit_seek();
            }
            None => self.flash(
                NoticeLevel::Warn,
                "/seek 1:23 · /seek +30 · /seek -10 · /seek 50%",
            ),
        }
    }

    // ---------- мышь ----------

    fn progress_ms_at(&self, col: u16) -> Option<u32> {
        let (x, _, w) = self.layout.progress?;
        let dur = self.duration();
        if dur == 0 || w < 2 {
            return None;
        }
        let frac = (col.clamp(x, x + w - 1) - x) as f64 / (w - 1) as f64;
        Some((frac * dur as f64) as u32)
    }

    fn on_mouse(&mut self, m: MouseEvent) -> Action {
        let on_progress = self
            .layout
            .progress
            .is_some_and(|(x, y, w)| m.row == y && m.column + 1 >= x && m.column <= x + w);
        let inside = |r: Option<ratatui::layout::Rect>| {
            r.is_some_and(|r| {
                m.column >= r.x && m.column < r.right() && m.row >= r.y && m.row < r.bottom()
            })
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if on_progress => {
                if let Some(ms) = self.progress_ms_at(m.column) {
                    self.set_seek_target(ms as i64, 0, true);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.seek.is_some_and(|p| p.dragging) => {
                if let Some(ms) = self.progress_ms_at(m.column) {
                    self.set_seek_target(ms as i64, 0, true);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.seek.is_some_and(|p| p.dragging) => {
                self.commit_seek()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // двойной клик по строке списка — то же, что enter
                let double = self.last_click.is_some_and(|(t, x, y)| {
                    t.elapsed() < Duration::from_millis(400) && x == m.column && y == m.row
                });
                self.last_click = Some((Instant::now(), m.column, m.row));
                if double && self.viz.is_none() {
                    return self.activate();
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir = if m.kind == MouseEventKind::ScrollUp {
                    1
                } else {
                    -1
                };
                if self.viz.is_some() || inside(self.layout.player) {
                    self.seek_step(dir);
                } else if inside(self.layout.library) && !self.searching() && !self.cmd_open() {
                    self.focus = Focus::Library;
                    self.move_sel(-dir as i32);
                } else {
                    if self.focus == Focus::Library && !self.searching() {
                        self.focus = Focus::List;
                    }
                    self.move_sel(-dir as i32);
                }
            }
            _ => {}
        }
        Action::None
    }

    // ---------- голос (караоке) ----------

    /// Сколько голоса слышно, 0..=100.
    pub fn voice_level(&self) -> u8 {
        100 - self.st.vocal_cut.min(100)
    }

    fn set_voice_level(&mut self, level: u8) {
        let cut = 100 - level.min(100);
        if cut > 0 {
            self.last_vocal_cut = cut;
        }
        self.st.vocal_cut = cut;
        self.req(Request::Vocals { cut });
        let msg = match cut {
            0 => "голос: как в записи".to_string(),
            100 => "голос убран".to_string(),
            _ => format!("голос: {}%", 100 - cut),
        };
        self.flash(NoticeLevel::Info, msg);
    }

    fn toggle_vocals(&mut self) {
        if self.st.vocal_cut > 0 {
            self.set_voice_level(100);
        } else {
            self.set_voice_level(100 - self.last_vocal_cut);
        }
    }

    fn vocals_command(&mut self, arg: &str) {
        match arg.trim().trim_end_matches('%').parse::<u8>() {
            Ok(v) => self.set_voice_level(v),
            Err(_) if arg.trim().is_empty() => self.toggle_vocals(),
            Err(_) => self.flash(
                NoticeLevel::Warn,
                "/vocals 0–100 — сколько голоса оставить; без числа — вкл/выкл",
            ),
        }
    }

    // ---------- эквалайзер ----------

    fn eq_command(&mut self, arg: &str) {
        if arg.is_empty() {
            self.open_view(ListView::new("Эквалайзер", ViewKind::Eq), None, false);
            return;
        }
        let nums: Vec<f32> = arg
            .split_whitespace()
            .filter_map(|w| w.trim_start_matches('+').parse().ok())
            .collect();
        if nums.len() == sp_engine::eq::BANDS {
            self.set_eq_gains(nums);
        } else if nums.is_empty() {
            self.set_eq_preset(arg.trim().to_lowercase());
        } else {
            self.flash(
                NoticeLevel::Warn,
                "нужно 5 чисел в дБ: 60 Гц, 250 Гц, 1 кГц, 4 кГц, 12 кГц",
            );
        }
    }

    fn set_eq_preset(&mut self, name: String) {
        if let Some(g) = sp_engine::eq::preset(&name) {
            self.st.eq = sp_proto::EqInfo {
                name: name.clone(),
                gains: g.to_vec(),
            };
        }
        self.req(Request::Eq {
            preset: Some(name),
            gains: None,
        });
    }

    fn set_eq_gains(&mut self, gains: Vec<f32>) {
        let gains: Vec<f32> = gains
            .into_iter()
            .map(|g| g.clamp(-sp_engine::eq::MAX_DB, sp_engine::eq::MAX_DB))
            .collect();
        self.st.eq = sp_proto::EqInfo {
            name: "custom".into(),
            gains: gains.clone(),
        };
        self.req(Request::Eq {
            preset: None,
            gains: Some(gains),
        });
    }

    /// Клавиши на экране эквалайзера. `true` — обработано.
    fn on_eq_key(&mut self, k: KeyEvent) -> bool {
        let bands = sp_engine::eq::BANDS;
        let mut gains = self.st.eq.gains.clone();
        gains.resize(bands, 0.0);
        let presets = sp_engine::eq::PRESETS;
        let cur = presets.iter().position(|(n, _)| *n == self.st.eq.name);
        match k.code {
            KeyCode::Left if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.eq_band = self.eq_band.saturating_sub(1)
            }
            KeyCode::Right if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.eq_band = (self.eq_band + 1).min(bands - 1)
            }
            KeyCode::Up | KeyCode::Down => {
                let d = if k.code == KeyCode::Up { 1.0 } else { -1.0 };
                gains[self.eq_band] = (gains[self.eq_band] + d).round();
                self.set_eq_gains(gains);
            }
            KeyCode::Tab => {
                let next = cur.map_or(0, |i| (i + 1) % presets.len());
                self.set_eq_preset(presets[next].0.to_string());
            }
            KeyCode::BackTab => {
                let prev = cur.map_or(0, |i| (i + presets.len() - 1) % presets.len());
                self.set_eq_preset(presets[prev].0.to_string());
            }
            _ => return false,
        }
        true
    }

    // ---------- клавиатура ----------

    fn on_input_changed(&mut self) {
        self.cmd_sel = 0;
        self.search.sel = 0;
        self.search.scroll = 0;
        let text = self.input.text().trim().to_string();
        if self.searching()
            && normalize_uri(&text).is_none()
            && text.chars().count() >= 2
            && text != self.search.requested
        {
            self.search.due = Some(Instant::now() + Duration::from_millis(220));
        }
        if !self.searching() {
            self.search.due = None;
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut Input)) {
        f(&mut self.input);
        self.on_input_changed();
    }

    fn on_key(&mut self, k: KeyEvent) -> Action {
        if k.kind != KeyEventKind::Press {
            return Action::None;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let empty = self.input.is_empty();

        if self.viz.is_some() {
            if let Some(a) = self.on_viz_key(k, ctrl) {
                return a;
            }
        } else if ctrl && k.code == KeyCode::Char('v') {
            self.toggle_viz();
            return Action::None;
        }
        if empty
            && !ctrl
            && self.focus == Focus::List
            && self.view().is_some_and(|v| v.kind == ViewKind::Eq)
        {
            if self.on_eq_key(k) {
                return Action::None;
            }
        }

        if ctrl {
            match k.code {
                KeyCode::Char('c') => {
                    if !empty {
                        self.edit(Input::clear);
                        return Action::None;
                    }
                    return Action::Quit;
                }
                KeyCode::Char('d') if empty => return Action::Quit,
                KeyCode::Char('n') => self.req(Request::Next),
                KeyCode::Char('p') => self.req(Request::Prev),
                KeyCode::Char('l') => self.req(Request::Like {
                    uri: None,
                    on: None,
                }),
                KeyCode::Char('s') => self.req(Request::Shuffle { on: None }),
                KeyCode::Char('r') => self.req(Request::Repeat { mode: None }),
                KeyCode::Char('t') => self.toggle_lyrics(),
                KeyCode::Char('f') => self.seek_step(1),
                KeyCode::Char('b') => self.seek_step(-1),
                KeyCode::Char('u') => self.edit(Input::clear),
                KeyCode::Char('w') => self.edit(Input::delete_word),
                KeyCode::Char('a') => self.input.home(),
                KeyCode::Char('e') => self.input.end(),
                KeyCode::Char('j') => self.move_sel(1),
                KeyCode::Char('k') => self.move_sel(-1),
                _ => {}
            }
            return Action::None;
        }

        if shift {
            match k.code {
                KeyCode::Left => {
                    self.seek_step(-1);
                    return Action::None;
                }
                KeyCode::Right => {
                    self.seek_step(1);
                    return Action::None;
                }
                KeyCode::Up => {
                    self.seek_line(-1);
                    return Action::None;
                }
                KeyCode::Down => {
                    self.seek_line(1);
                    return Action::None;
                }
                _ => {}
            }
        }

        let page = (self.layout.list_height.max(4) - 2) as i32;
        match k.code {
            KeyCode::Char(' ') if empty => self.req(Request::Toggle),
            KeyCode::Char('+') | KeyCode::Char('=') if empty => {
                self.req(Request::VolumeBy { delta: 5 })
            }
            KeyCode::Char('-') if empty => self.req(Request::VolumeBy { delta: -5 }),
            KeyCode::Up => self.move_sel(-1),
            KeyCode::Down => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-page),
            KeyCode::PageDown => self.move_sel(page),
            KeyCode::Home if empty => self.move_sel(i32::MIN / 2),
            KeyCode::End if empty => self.move_sel(i32::MAX / 2),
            KeyCode::Enter => return self.activate(),
            KeyCode::Tab => self.enqueue_selected(),
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::List if self.layout.show_library => Focus::Library,
                    _ => Focus::List,
                }
            }
            KeyCode::Esc => {
                if !empty {
                    self.edit(Input::clear);
                } else {
                    self.go_back();
                }
            }
            KeyCode::Left if empty => match self.focus {
                Focus::List => self.go_back(),
                Focus::Library => {}
            },
            KeyCode::Right if empty => match self.focus {
                Focus::Library => self.focus = Focus::List,
                Focus::List => self.open_selected(),
            },
            KeyCode::Right if self.input.at_end() && self.searching() => self.open_selected(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Backspace if empty => self.go_back(),
            KeyCode::Backspace => self.edit(Input::backspace),
            KeyCode::Delete => self.edit(Input::delete),
            KeyCode::Char(c) => self.edit(|i| i.insert(c)),
            _ => {}
        }
        Action::None
    }
}

/// Главный цикл TUI.
pub async fn run(client: Client, mut events: mpsc::UnboundedReceiver<Event>) -> Result<()> {
    client
        .request(Request::Subscribe {
            spectrum: true,
            wave: false,
        })
        .await?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(client.clone(), tx);

    if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(800), events.recv()).await {
        app.on_event(ev);
    }

    let mouse = std::env::var("SP_MOUSE")
        .map(|v| v != "0")
        .unwrap_or_else(|_| sp_engine::Config::load().map(|c| c.mouse).unwrap_or(true));
    let mut tui = Tui::new(mouse)?;
    let mut keys = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let result: Result<()> = async {
        loop {
            app.prepare();
            tui.draw(|f| view::draw(f, &mut app))?;

            let action = tokio::select! {
                ev = keys.next() => match ev {
                    Some(Ok(TermEvent::Key(k))) => app.on_key(k),
                    Some(Ok(TermEvent::Mouse(m))) => app.on_mouse(m),
                    Some(Ok(TermEvent::Paste(s))) => {
                        app.edit(|i| i.insert_str(&s));
                        Action::None
                    }
                    Some(Ok(_)) => Action::None,
                    Some(Err(_)) | None => Action::Quit,
                },
                ev = events.recv() => match ev {
                    Some(ev) => {
                        app.on_event(ev);
                        Action::None
                    }
                    None => Action::Quit,
                },
                Some(m) = rx.recv() => {
                    app.on_msg(m);
                    Action::None
                }
                _ = tick.tick() => Action::None,
            };

            match action {
                Action::None => {}
                Action::Quit => break,
                Action::Login => {
                    // останавливаем чтение клавиатуры: иначе оно съест ввод Client ID
                    drop(std::mem::replace(&mut keys, EventStream::new()));
                    tui.suspend()?;
                    let web_only = app.st.conn == Conn::Online;
                    let r = crate::cli::login(web_only, None).await;
                    if let Err(e) = &r {
                        eprintln!("  ✗ {e:#}");
                    }
                    if let Ok(Response::State(s)) = client.request(Request::Reload).await {
                        app.st = *s;
                    }
                    app.library_requested = false;
                    app.ensure_library();
                    tui.resume()?;
                    match r {
                        Ok(_) => app.flash(NoticeLevel::Info, "вход выполнен"),
                        Err(e) => app.flash(NoticeLevel::Error, format!("{e:#}")),
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    tui.restore()?;
    if app.stop_daemon {
        let _ = client.request(Request::Shutdown).await;
        println!("  · музыка выключена");
    } else if app.st.playing {
        if let Some(t) = &app.st.track {
            println!("  ♪ {} — {}", t.name, t.artists_joined());
        }
        println!("  · музыка играет дальше · sp — вернуться · sp stop — выключить");
    }
    result
}
