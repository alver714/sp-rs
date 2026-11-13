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
                (130, "Love, love is a verb"),
                (138, "Love is a doing word"),
                (146, "Fearless on my breath"),
                (154, "Gentle impulsion"),
                (160, "Shakes me, makes me lighter"),
                (168, "Fearless on my breath"),
                (176, "Teardrop on the fire"),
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
        t.contains("Shakes me, makes me lighter") && t.contains("Текст"),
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

    if let Ok(path) = std::env::var("SP_SNAPSHOT_OUT") {
        std::fs::write(path, html(&shots)).unwrap();
    }
}
