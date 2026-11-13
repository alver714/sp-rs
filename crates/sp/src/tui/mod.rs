//! Полноэкранный плеер: библиотека слева, список в центре, обложка и текст справа,
//! плеер и строка ввода внизу. Печать — поиск, `/` — команды.

pub mod cover;
pub mod input;
pub mod term;
pub mod theme;
mod view;

#[cfg(test)]
mod snapshot;

use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt;
use ratatui::crossterm::event::{
    Event as TermEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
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
}

pub struct ListView {
    pub title: String,
    pub kind: ViewKind,
    pub uri: Option<String>,
    pub tracks: Vec<Track>,
    pub colls: Vec<Collection>,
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
    tx: mpsc::UnboundedSender<Msg>,
    seq: u64,
    pub started: Instant,
    library_requested: bool,
    stop_daemon: bool,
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
            tx,
            seq: 0,
            started: Instant::now(),
            library_requested: false,
            stop_daemon: false,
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
                self.spectrum = b;
                self.last_spectrum = Instant::now();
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
        let small = self.layout.small_cover;
        let a1 = self.want_cover(big_url, big);
        let a2 = self.want_cover(small_url, small);
        if let Some(a) = a1.or(a2) {
            self.theme.accent = a;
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
            ViewKind::Lyrics | ViewKind::Help => vec![],
        };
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
        if !cmd.args.is_empty() && !has_args {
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
                KeyCode::Char('f') => self.req(Request::SeekBy { delta_ms: 10_000 }),
                KeyCode::Char('b') => self.req(Request::SeekBy { delta_ms: -10_000 }),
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
                    self.req(Request::SeekBy { delta_ms: -5_000 });
                    return Action::None;
                }
                KeyCode::Right => {
                    self.req(Request::SeekBy { delta_ms: 5_000 });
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
        .request(Request::Subscribe { spectrum: true })
        .await?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(client.clone(), tx);

    if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(800), events.recv()).await {
        app.on_event(ev);
    }

    let mut tui = Tui::new()?;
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
