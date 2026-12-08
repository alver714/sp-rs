//! Снимки интерфейса на тестовых данных: текстом в тестах и HTML для глаз.
//! `SP_SNAPSHOT_OUT=/абсолютный/путь/snap.html cargo test -p sp snapshot` — записать HTML.

use std::fmt::Write as _;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use sp_proto::client::Client;
use sp_proto::{
    Collection, CollectionKind, Conn, LyricLine, Lyrics, PlayerState, Repeat, SearchResults, Track,
    now_ms,
};

use super::cover::Cover;
use super::viz::{Viz, VizMode};
use super::{App, Focus, LIKED_TITLE, LIKED_URI, ListView, LyricsState, RightPane, ViewKind, view};

fn track(name: &str, artist: &str, album: &str, dur: u32) -> Track {
    Track {
        uri: format!("spotify:track:{}", name.to_lowercase().replace(' ', "")),
        name: name.into(),
        artists: vec![artist.into()],
        album: album.into(),
        album_uri: Some("spotify:album:x".into()),
        duration_ms: dur,
        cover: Some("cover".into()),
        cover_small: Some("cover".into()),
    }
}

fn cover_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(64, 64, |x, y| {
        let dx = x as f32 - 40.0;
        let dy = y as f32 - 26.0;
        let glow = (1.0 - (dx * dx + dy * dy).sqrt() / 30.0).max(0.0);
        image::Rgb([
            (18.0 + y as f32 * 0.6 + glow * 230.0).min(255.0) as u8,
            (14.0 + glow * 120.0).min(255.0) as u8,
            (40.0 + x as f32 * 0.5 + glow * 30.0).min(255.0) as u8,
        ])
    });
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

fn spectrum() -> Vec<u8> {
    (0..48)
        .map(|i| {
            let x = i as f32;
            let v = 0.85 * (-((x - 7.0) / 6.0).powi(2)).exp()
                + 0.55 * (-((x - 22.0) / 5.0).powi(2)).exp()
                + 0.35 * (-((x - 36.0) / 7.0).powi(2)).exp()
                + 0.12 * (x * 1.7).sin().abs();
            (v.min(1.0) * 255.0) as u8
        })
        .collect()
}

fn liked() -> Vec<Track> {
    let mut v = vec![
        track("Teardrop", "Massive Attack", "Mezzanine", 329_000),
        track("Weird Fishes/Arpeggi", "Radiohead", "In Rainbows", 318_000),
        track("Roads", "Portishead", "Dummy", 305_000),
        track("Angel", "Massive Attack", "Mezzanine", 379_000),
        track("Glory Box", "Portishead", "Dummy", 301_000),
        track("Svefn-g-englar", "Sigur Rós", "Ágætis byrjun", 604_000),
    ];
    for i in 0..30 {
        v.push(track(
            &format!("Song number {i}"),
            "Some Artist",
            "Some Album",
            200_000 + i * 1000,
        ));
    }
    v
}

async fn app() -> App {
    let (a, _b) = tokio::net::UnixStream::pair().unwrap();
    let (client, _ev) = Client::from_stream(a);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(client, tx);
    app.theme.truecolor = true;
    app.library_requested = true;
    app.st = PlayerState {
        conn: Conn::Online,
        user: Some("alex".into()),
        web_api: true,
        track: Some(track("Teardrop", "Massive Attack", "Mezzanine", 329_000)),
        playing: true,
        loading: false,
        position_ms: 161_000,
        position_at: now_ms(),
        volume: 70,
        shuffle: true,
        repeat: Repeat::All,
        liked: Some(true),
        context: Some(LIKED_TITLE.into()),
        up_next: liked().into_iter().skip(1).take(12).collect(),
        up_next_total: 212,
        ..Default::default()
    };
    app.spectrum = spectrum();
    app.liked = Some(liked());
    app.playlists = Some(
        [
            "Discover Weekly",
            "Release Radar",
            "Ночь",
            "Trip-hop forever",
            "Для бега",
        ]
        .iter()
        .enumerate()
        .map(|(i, n)| Collection {
            uri: format!("spotify:playlist:{i}"),
            kind: CollectionKind::Playlist,
            name: n.to_string(),
            subtitle: "alex".into(),
            cover: None,
            total: Some(30 + i as u32),
        })
        .collect(),
    );
    let mut v = ListView::new(LIKED_TITLE, ViewKind::Tracks);
    v.uri = Some(LIKED_URI.into());
    v.tracks = liked();
    v.sel = 1;
    app.stack.push(v);
    app
}

/// Рисует дважды: первый проход узнаёт размеры обложек, второй — с ними.
fn render(app: &mut App, w: u16, h: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::draw(f, app)).unwrap();
    let png = cover_png();
    for size in [app.layout.big_cover, app.layout.small_cover]
        .into_iter()
        .flatten()
    {
        let c = Cover::decode(&png, size.0, size.1).unwrap();
        app.theme.accent = c.accent;
        app.covers.put("cover".into(), size.0, size.1, Some(c));
    }
    term.draw(|f| view::draw(f, app)).unwrap();
    term.backend().buffer().clone()
}

fn text(buf: &Buffer) -> String {
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

fn css(c: Color, default: &str) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("rgb({r},{g},{b})"),
        _ => default.into(),
    }
}

fn html(shots: &[(String, Buffer)]) -> String {
    let mut out = String::from(
        "<!doctype html><meta charset=utf-8><title>sp snapshots</title><style>\
         body{background:#111;color:#ddd;font:13px/1.0 Menlo,monospace;padding:16px}\
         h3{font:600 13px -apple-system,sans-serif;color:#888;margin:24px 0 6px}\
         pre{background:#1b1b1d;padding:10px 12px;border-radius:8px;display:inline-block;margin:0;line-height:16px}\
         span{white-space:pre}</style>",
    );
    for (title, buf) in shots {
        let _ = write!(out, "<h3>{title}</h3><pre>");
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let cell = &buf[(x, y)];
                let bold = if cell.modifier.contains(Modifier::BOLD) {
                    "font-weight:700;"
                } else {
                    ""
                };
                let sym = match cell.symbol() {
                    "<" => "&lt;",
                    ">" => "&gt;",
                    "&" => "&amp;",
                    s => s,
                };
                let _ = write!(
                    out,
                    "<span style=\"color:{};background:{};{bold}\">{sym}</span>",
                    css(cell.fg, "#ddd"),
                    css(cell.bg, "transparent")
                );
            }
            out.push('\n');
        }
        out.push_str("</pre>");
    }
    out
}

#[tokio::test]
async fn snapshot() {
    let mut shots: Vec<(String, Buffer)> = vec![];

    // широкий: библиотека, список, обложка и очередь
    let mut a = app().await;
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    for s in [
        "Библиотека",
        "Любимые треки · 36",
        "Discover Weekly",
        "Сейчас играет",
        "Далее · 212",
        "2:41",
        "5:29",
        "Название",
    ] {
        assert!(t.contains(s), "нет «{s}»:\n{t}");
    }
    assert!(a.layout.big_cover.is_some() && a.layout.show_right);
    println!("{t}");
    shots.push(("Широкий терминал 140×40".into(), b));

    // поиск: любимые мгновенно + Spotify
    let mut a = app().await;
    a.input.set("portis");
    a.search.requested = "portis".into();
    a.search.results = Some((
        "portis".into(),
        SearchResults {
            tracks: vec![track("Sour Times", "Portishead", "Dummy", 254_000)],
            albums: vec![Collection {
                uri: "spotify:album:1".into(),
                kind: CollectionKind::Album,
                name: "Dummy".into(),
                subtitle: "Portishead · 1994".into(),
                cover: None,
                total: Some(11),
            }],
            artists: vec![],
            playlists: vec![],
        },
    ));
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("Поиск «portis»") && t.contains("Из любимых") && t.contains("Glory Box"),
        "{t}"
    );
    assert!(t.contains("Sour Times") && t.contains("Альбомы"), "{t}");
    shots.push(("Поиск «portis»".into(), b));

    // команды поверх списка
    let mut a = app().await;
    a.input.set("/");
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("Команды") && t.contains("/liked") && t.contains("/lyrics"),
        "{t}"
    );
    shots.push(("Команды".into(), b));

    // текст песни справа
    let mut a = app().await;
    a.right = RightPane::Lyrics;
    a.lyrics = LyricsState::Ready(
        "spotify:track:teardrop".into(),
        Some(Lyrics {
            track_uri: "spotify:track:teardrop".into(),
            synced: [
                (130, "Свет в окне горит до утра"),
                (138, "Мы идём по мокрому асфальту"),
                (146, "Город шепчет нам вслед"),
                (154, "И гаснут фонари"),
                (160, "Ветер тянет нас к реке"),
                (168, "Город шепчет нам вслед"),
                (176, "Тишина за поворотом"),
            ]
            .iter()
            .map(|(s, t)| LyricLine {
                ms: s * 1000,
                text: t.to_string(),
            })
            .collect(),
            plain: None,
        }),
    );
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("Ветер тянет нас к реке") && t.contains("Текст"),
        "{t}"
    );
    shots.push(("Текст песни справа (^T)".into(), b));

    // средний: без правой колонки, обложка в плеере, фокус на библиотеке
    let mut a = app().await;
    a.focus = Focus::Library;
    a.lib_sel = 3;
    let b = render(&mut a, 100, 30);
    let t = text(&b);
    assert!(
        !a.layout.show_right && a.layout.small_cover.is_some(),
        "{t}"
    );
    println!("{t}");
    shots.push(("Средний 100×30, фокус на библиотеке".into(), b));

    // узкий и низкий
    let mut a = app().await;
    a.st.playing = false;
    let b = render(&mut a, 72, 20);
    let t = text(&b);
    assert!(t.contains("пауза") && !t.contains("Библиотека"), "{t}");
    println!("{t}");
    shots.push(("Узкий 72×20, пауза".into(), b));

    // без входа
    let mut a = app().await;
    a.st = PlayerState {
        conn: Conn::NeedLogin,
        volume: 70,
        ..Default::default()
    };
    a.stack.clear();
    a.liked = None;
    a.playlists = None;
    a.spectrum.clear();
    let b = render(&mut a, 120, 32);
    let t = text(&b);
    assert!(t.contains("/login"), "{t}");
    shots.push(("Нужен вход".into(), b));

    // справка
    let mut a = app().await;
    a.stack
        .push(ListView::new("Клавиши и команды", ViewKind::Help));
    let b = render(&mut a, 140, 40);
    assert!(text(&b).contains("Навигация"));
    shots.push(("Справка /help".into(), b));

    // эквалайзер
    let mut a = app().await;
    a.st.eq = sp_proto::EqInfo {
        name: "bass".into(),
        gains: vec![6.0, 3.0, 0.0, 0.0, 0.0],
    };
    a.stack.push(ListView::new("Эквалайзер", ViewKind::Eq));
    a.eq_band = 1;
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("60 Гц") && t.contains("12 кГц") && t.contains("+6 дБ") && t.contains("bass"),
        "{t}"
    );
    assert!(t.contains("EQ"), "индикатор в плеере: {t}");
    println!("{t}");
    shots.push(("Эквалайзер (/eq), пресет bass".into(), b));

    // управление с телефона
    let mut a = app().await;
    a.st.remote = Some("iPhone Саши".into());
    a.st.context = Some("Spotify Connect · iPhone Саши".into());
    a.st.up_next.clear();
    a.st.up_next_total = 0;
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("Spotify Connect · iPhone") && t.contains("очередью управляет"),
        "{t}"
    );
    shots.push(("Spotify Connect: управляет телефон".into(), b));

    // устройства
    let mut a = app().await;
    let mut v = ListView::new("Устройства", ViewKind::Devices);
    v.devices = vec![
        sp_proto::Device {
            id: "1".into(),
            name: "iPhone Саши".into(),
            kind: "Smartphone".into(),
            active: true,
            volume: Some(60),
            this: false,
            restricted: false,
        },
        sp_proto::Device {
            id: "2".into(),
            name: "sp · MacBook Pro".into(),
            kind: "Computer".into(),
            active: false,
            volume: Some(70),
            this: true,
            restricted: false,
        },
        sp_proto::Device {
            id: "3".into(),
            name: "Гостиная".into(),
            kind: "Speaker".into(),
            active: false,
            volume: Some(35),
            this: false,
            restricted: false,
        },
        sp_proto::Device {
            id: "4".into(),
            name: "Samsung TV".into(),
            kind: "TV".into(),
            active: false,
            volume: None,
            this: false,
            restricted: true,
        },
    ];
    v.sel = 2;
    a.stack.push(v);
    let b = render(&mut a, 140, 40);
    let t = text(&b);
    assert!(
        t.contains("Устройства · 4")
            && t.contains("телефон")
            && t.contains("▶ играет")
            && t.contains("это sp"),
        "{t}"
    );
    assert!(t.contains("перенести музыку сюда"), "{t}");
    println!("{t}");
    shots.push(("Устройства (/devices)".into(), b));

    // визуализатор, все режимы
    let wave: Vec<i8> = (0..512)
        .map(|i| {
            let x = i as f32;
            ((x * 0.09).sin() * 70.0 + (x * 0.31).sin() * 25.0 + (x * 0.023).sin() * 20.0) as i8
        })
        .collect();
    for mode in super::viz::MODES {
        let mut a = app().await;
        let mut v = Viz::new(mode);
        v.on_wave(wave.clone());
        for k in 0..120 {
            let frame: Vec<u8> = spectrum()
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let wob = ((k as f32 * 0.25 + i as f32 * 0.4).sin() * 0.5 + 0.5) * 0.6 + 0.4;
                    (*b as f32 * wob) as u8
                })
                .collect();
            v.on_spectrum(&frame);
        }
        a.viz = Some(v);
        a.lyrics = LyricsState::Ready(
            "spotify:track:teardrop".into(),
            Some(Lyrics {
                track_uri: "spotify:track:teardrop".into(),
                synced: vec![
                    LyricLine {
                        ms: 152_000,
                        text: "Свет в окне горит до утра".into(),
                    },
                    LyricLine {
                        ms: 158_000,
                        text: "Мы идём по мокрому асфальту".into(),
                    },
                    LyricLine {
                        ms: 164_000,
                        text: "Город шепчет нам вслед".into(),
                    },
                    LyricLine {
                        ms: 170_000,
                        text: "И гаснут фонари".into(),
                    },
                ],
                plain: None,
            }),
        );
        // в частицах обложка «взрывается» на ударе
        if let Some(v) = a.viz.as_mut() {
            v.kick = if mode == VizMode::Particles { 0.5 } else { 0.0 };
        }
        let b = render(&mut a, 120, 36);
        let b = if matches!(mode, VizMode::Stars | VizMode::Particles) {
            render(&mut a, 120, 36)
        } else {
            b
        };
        let t = text(&b);
        assert!(t.contains(mode.title()) && t.contains("esc"), "{t}");
        if mode == VizMode::Karaoke {
            // голос убран — видно в углу
            a.st.vocal_cut = 100;
            let b2 = render(&mut a, 120, 36);
            assert!(text(&b2).contains("голос убран"), "{}", text(&b2));
            // строка 158 с → 164 с, сейчас 161 с: она крупно и наполовину залита, соседние мелко
            assert!(
                t.contains("Свет в окне горит до утра") && t.contains("Город шепчет нам вслед"),
                "{t}"
            );
            let quads = t.chars().filter(|c| "▘▝▖▗▀▄▌▐▛▜▙▟▞▚█".contains(*c)).count();
            assert!(
                quads > 100 || super::bigtext::BigFont::load().is_none(),
                "крупный текст не нарисован: {t}"
            );
        }
        if mode == VizMode::Stars {
            assert!(
                t.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
                "нет звёзд: {t}"
            );
        }
        if mode == VizMode::Cover {
            assert!(
                t.contains("Мы идём по мокрому асфальту") && a.layout.big_cover.is_some(),
                "{t}"
            );
        }
        if mode == VizMode::Scope {
            assert!(
                t.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
                "нет точек Брайля: {t}"
            );
        }
        shots.push((format!("Визуализатор · {}", mode.title()), b));
    }

    if let Ok(path) = std::env::var("SP_SNAPSHOT_OUT") {
        std::fs::write(path, html(&shots)).unwrap();
    }
}

// ---------- перемотка: что уходит демону ----------

mod seek {
    use std::time::Duration;

    use ratatui::crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use sp_proto::{ClientMsg, LyricLine, Lyrics, Request};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::UnixStream;

    use super::super::{App, LyricsState, parse_seek_arg, seek_step_ms};
    use super::{render, track};

    /// Приложение с треком на паузе (позиция не уплывает) и «демоном» на другом конце сокета.
    async fn app_with_daemon() -> (App, tokio::io::Lines<BufReader<UnixStream>>) {
        let (a, b) = UnixStream::pair().unwrap();
        let (client, _ev) = sp_proto::client::Client::from_stream(a);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(client, tx);
        app.st.track = Some(track("Song", "Artist", "Album", 300_000));
        app.st.position_ms = 100_000;
        app.st.playing = false;
        (app, BufReader::new(b).lines())
    }

    async fn next_req(lines: &mut tokio::io::Lines<BufReader<UnixStream>>) -> Option<Request> {
        let read = tokio::time::timeout(Duration::from_millis(500), lines.next_line()).await;
        let line = read.ok()?.ok()??;
        Some(serde_json::from_str::<ClientMsg>(&line).ok()?.req)
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    #[test]
    fn steps_and_args() {
        assert_eq!(seek_step_ms(0), 5_000);
        assert_eq!(seek_step_ms(4), 10_000);
        assert_eq!(seek_step_ms(20), 60_000);
        assert_eq!(parse_seek_arg("1:23", 0, 300_000), Some(83_000));
        assert_eq!(parse_seek_arg("+30", 100_000, 300_000), Some(130_000));
        assert_eq!(parse_seek_arg("-1:00", 30_000, 300_000), Some(0));
        assert_eq!(parse_seek_arg("50%", 0, 300_000), Some(150_000));
        assert_eq!(parse_seek_arg("999", 0, 300_000), Some(299_500));
        assert_eq!(parse_seek_arg("abc", 0, 300_000), None);
    }

    #[tokio::test]
    async fn held_key_accelerates_and_sends_one_request() {
        let (mut app, mut lines) = app_with_daemon().await;
        // держим ⇧→: 5 + 5 + 5 + 10 + 10 = 35 с
        for _ in 0..5 {
            app.on_key(shift(KeyCode::Right));
        }
        assert_eq!(app.display_pos(), 135_000);
        assert!(
            next_req(&mut lines).await.is_none(),
            "пока держим — запросов нет"
        );
        tokio::time::sleep(Duration::from_millis(320)).await;
        app.prepare();
        assert!(matches!(
            next_req(&mut lines).await,
            Some(Request::Seek { ms: 135_000 })
        ));
        assert!(app.seek.is_none());
    }

    #[tokio::test]
    async fn lyric_line_jumps() {
        let (mut app, mut lines) = app_with_daemon().await;
        app.lyrics = LyricsState::Ready(
            "spotify:track:song".into(),
            Some(Lyrics {
                track_uri: "spotify:track:song".into(),
                synced: [90_000, 99_000, 110_000, 120_000]
                    .iter()
                    .map(|&ms| LyricLine {
                        ms,
                        text: format!("строка {ms}"),
                    })
                    .collect(),
                plain: None,
            }),
        );
        app.on_key(shift(KeyCode::Down)); // со 100 с на строку 110 с (чуть раньше)
        assert_eq!(app.display_pos(), 109_750);
        app.on_key(shift(KeyCode::Down)); // ещё строка вперёд — от новой позиции
        assert_eq!(app.display_pos(), 119_750);
        app.on_key(shift(KeyCode::Up));
        assert_eq!(app.display_pos(), 109_750);
        tokio::time::sleep(Duration::from_millis(320)).await;
        app.prepare();
        assert!(matches!(
            next_req(&mut lines).await,
            Some(Request::Seek { ms: 109_750 })
        ));
    }

    #[tokio::test]
    async fn mouse_click_and_drag_on_progress() {
        let (mut app, mut lines) = app_with_daemon().await;
        render(&mut app, 120, 36);
        let (x, y, w) = app.layout.progress.expect("полоса прогресса нарисована");
        let at = |frac: f64| x + ((w - 1) as f64 * frac).round() as u16;
        let ev = |kind, col| MouseEvent {
            kind,
            column: col,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), at(0.5)));
        app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), at(0.75)));
        assert!(
            next_req(&mut lines).await.is_none(),
            "пока тянем — запросов нет"
        );
        let target = app.display_pos();
        assert!((target as i64 - 225_000).abs() < 3_000, "{target}");
        app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), at(0.75)));
        match next_req(&mut lines).await {
            Some(Request::Seek { ms }) => assert_eq!(ms, target),
            other => panic!("ждали Seek, пришло {other:?}"),
        }
        // колёсико над плеером — перемотка
        let (px, py) = (
            app.layout.player.unwrap().x + 2,
            app.layout.player.unwrap().y + 1,
        );
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: px,
            row: py,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(wheel);
        assert_eq!(app.display_pos(), target + 5_000);
    }
}
