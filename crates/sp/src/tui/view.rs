//! Отрисовка полноэкранного интерфейса.
//!
//! ```text
//! ╭ Библиотека ─╮╭ Любимые треки · 834 ─────────────╮╭ Сейчас играет ─╮
//! │ ♥ Любимые   ││  #  Название   Артист   Альбом   ││ [обложка]      │
//! │ ☰ Очередь   ││ ▶ 1 Teardrop   Massive  Mezzan…  ││ Teardrop       │
//! │ Плейлисты   ││                                  ││ Далее · 212    │
//! ╰─────────────╯╰──────────────────────────────────╯╰────────────────╯
//! ╭ ▶ играет ─────────────────────────────── Любимые треки · дальше 212 ╮
//! │ Teardrop · спектр · прогресс                                         │
//! ╰──────────────────────────────────────────────────────────────────────╯
//! › ввод
//!   подсказки
//! ```

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget};
use sp_proto::{CollectionKind, Conn, NoticeLevel, PlayerState, Repeat, Track, fmt_time};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme::Theme;
use super::{
    App, COMMANDS, Focus, Item, LIKED_URI, LibItem, LyricsState, RightPane, Row, ViewKind,
};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

const LIBRARY_W: u16 = 28;
const RIGHT_W: u16 = 38;

fn spinner(app: &App) -> &'static str {
    SPINNER[(app.started.elapsed().as_millis() / 90) as usize % SPINNER.len()]
}

/// Обрезает строку до `w` колонок, добавляя «…».
pub fn trunc(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > w.saturating_sub(1) {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

fn pad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    let fill = w.saturating_sub(t.width());
    format!("{t}{}", " ".repeat(fill))
}

fn rpad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    format!("{}{t}", " ".repeat(w.saturating_sub(t.width())))
}

fn row(r: Rect, y: u16, h: u16) -> Rect {
    let y = y.min(r.height);
    Rect {
        x: r.x,
        y: r.y + y,
        width: r.width,
        height: h.min(r.height - y),
    }
}

fn panel(th: &Theme, title: Vec<Span<'static>>, focused: bool) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if focused {
            th.accent_soft()
        } else {
            th.faint()
        }))
        .title(Line::from(title))
}

pub fn draw(f: &mut Frame, app: &mut App) {
    if app.viz.is_some() {
        return super::viz::draw(f, app);
    }
    let area = f.area();
    let bar_h = if area.height >= 24 { 7 } else { 5 };
    let [main, bar, input, footer] = Layout::vertical([
        Constraint::Min(4),
        Constraint::Length(bar_h),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let show_library = area.width >= 76;
    let show_right = area.width >= 112 && main.height >= 12;
    let mut cols = vec![];
    if show_library {
        cols.push(Constraint::Length(LIBRARY_W));
    }
    cols.push(Constraint::Min(20));
    if show_right {
        cols.push(Constraint::Length(RIGHT_W));
    }
    let parts = Layout::horizontal(cols).split(main);
    let mut i = 0;
    app.layout.show_library = show_library;
    app.layout.show_right = show_right;
    if !show_library && app.focus == Focus::Library {
        app.focus = Focus::List;
    }

    let buf = f.buffer_mut();
    if show_library {
        app.layout.library = Some(parts[i]);
        draw_library(buf, parts[i], app);
        i += 1;
    }
    let center = parts[i];
    draw_center(buf, center, app);
    i += 1;
    if show_right {
        draw_right(buf, parts[i], app);
    } else {
        app.layout.big_cover = None;
    }
    if !show_library {
        app.layout.library = None;
    }
    app.layout.player = Some(bar);
    app.layout.progress = None;
    draw_bar(buf, bar, app, !show_right);
    let cursor = draw_input(buf, input, app);
    draw_footer(buf, footer, app);
    if app.cmd_open() {
        draw_commands(buf, center, app);
    }
    f.set_cursor_position(cursor);
}

// ---------- библиотека ----------

fn draw_library(buf: &mut Buffer, rect: Rect, app: &mut App) {
    let th = app.theme;
    let focused = app.focus == Focus::Library && !app.searching() && !app.cmd_open();
    let block = panel(
        &th,
        vec![Span::styled(" Библиотека ", Style::new().fg(th.dim()))],
        focused,
    );
    let inner = block.inner(rect);
    block.render(rect, buf);
    let rows = app.lib_rows();
    let selectable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, Row::Item(_)))
        .map(|(i, _)| i)
        .collect();
    app.lib_sel = app.lib_sel.min(selectable.len().saturating_sub(1));
    let sel_row = selectable.get(app.lib_sel).copied();
    let h = inner.height as usize;
    app.lib_scroll = scroll_for(app.lib_scroll, sel_row, rows.len(), h);
    let open_uri = app.view().and_then(|v| v.uri.clone());
    let open_queue = app.view().is_some_and(|v| v.kind == ViewKind::Queue);
    let w = inner.width as usize;

    for (n, r) in rows.iter().enumerate().skip(app.lib_scroll).take(h) {
        let y = (n - app.lib_scroll) as u16;
        let line = match r {
            Row::Header(s) => {
                Line::from(Span::styled(format!(" {s}"), Style::new().fg(th.faint())))
            }
            Row::Note(s) => Line::from(Span::styled(
                format!(" {}", trunc(s, w - 1)),
                Style::new().fg(th.faint()),
            )),
            Row::Item(Item::Lib(item)) => {
                let selected = Some(n) == sel_row;
                let (icon, name, count, uri): (&str, String, String, Option<String>) = match item {
                    LibItem::Liked => (
                        "♥",
                        "Любимые треки".into(),
                        app.liked
                            .as_ref()
                            .map(|l| l.len().to_string())
                            .unwrap_or_default(),
                        Some(LIKED_URI.into()),
                    ),
                    LibItem::Queue => (
                        "≣",
                        "Очередь".into(),
                        app.st.up_next_total.to_string(),
                        None,
                    ),
                    LibItem::Devices => ("⇆", "Устройства".into(), String::new(), None),
                    LibItem::Playlist(i) => {
                        let p = app.playlists.as_ref().and_then(|p| p.get(*i));
                        (
                            "≡",
                            p.map(|p| p.name.clone()).unwrap_or_default(),
                            String::new(),
                            p.map(|p| p.uri.clone()),
                        )
                    }
                };
                let is_open = match item {
                    LibItem::Queue => open_queue,
                    LibItem::Devices => app.view().is_some_and(|v| v.kind == ViewKind::Devices),
                    _ => uri.is_some() && uri == open_uri,
                };
                let marker = if selected && focused {
                    Span::styled(
                        "❯",
                        Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::raw(" ")
                };
                let name_style = if selected && focused {
                    Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
                } else if is_open {
                    Style::new().fg(th.accent())
                } else {
                    Style::new()
                };
                let cw = count.width();
                let name_w = w.saturating_sub(4 + cw + 1);
                Line::from(vec![
                    marker,
                    Span::styled(
                        format!("{icon} "),
                        Style::new().fg(if is_open { th.accent() } else { th.faint() }),
                    ),
                    Span::styled(pad(&name, name_w), name_style),
                    Span::raw(" "),
                    Span::styled(count, Style::new().fg(th.faint())),
                ])
            }
            Row::Item(_) => Line::default(),
        };
        line.render(row(inner, y, 1), buf);
    }
}

fn scroll_for(scroll: usize, sel_row: Option<usize>, total: usize, h: usize) -> usize {
    let mut s = scroll;
    if let Some(sr) = sel_row {
        if sr < s {
            s = sr.saturating_sub(1);
        }
        if sr >= s + h {
            s = sr + 1 - h;
        }
        // заголовок секции над первым элементом
        if sr <= 1 {
            s = 0;
        }
    }
    s.min(total.saturating_sub(h))
}

// ---------- центр ----------

fn draw_center(buf: &mut Buffer, rect: Rect, app: &mut App) {
    let th = app.theme;
    let searching = app.searching();
    let focused = searching || (app.focus == Focus::List && !app.cmd_open());
    let mut title: Vec<Span> = vec![];
    if searching {
        title.push(Span::styled(" Поиск ", Style::new().fg(th.dim())));
        title.push(Span::styled(
            format!("«{}» ", trunc(app.input.text().trim(), 40)),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        if app.search.loading {
            title.push(Span::styled(
                format!("{} ", spinner(app)),
                Style::new().fg(th.dim()),
            ));
        }
    } else if let Some(v) = app.view() {
        title.push(Span::styled(
            format!(" {} ", trunc(&v.title, 50)),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        let count = match v.kind {
            ViewKind::Tracks => Some(v.tracks.len()),
            ViewKind::Collections => Some(v.colls.len()),
            ViewKind::Queue => Some(app.st.up_next_total),
            ViewKind::Devices => Some(v.devices.len()),
            _ => None,
        };
        if v.loading {
            title.push(Span::styled(
                format!("{} ", spinner(app)),
                Style::new().fg(th.dim()),
            ));
        } else if let Some(n) = count {
            title.push(Span::styled(format!("· {n} "), Style::new().fg(th.dim())));
        }
    } else {
        title.push(Span::styled(
            " sp ",
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ));
    }
    let block = panel(&th, title, focused);
    let inner = block.inner(rect);
    block.render(rect, buf);
    if inner.height == 0 {
        return;
    }
    app.layout.list_height = inner.height;

    let kind = if searching {
        None
    } else {
        app.view().map(|v| v.kind)
    };
    match kind {
        Some(ViewKind::Lyrics) => return draw_lyrics(buf, inner, app, true),
        Some(ViewKind::Eq) => return draw_eq(buf, inner, app),
        Some(ViewKind::Help) => {
            Paragraph::new(help_lines(&th)).render(inner, buf);
            return;
        }
        _ => {}
    }

    let rows = app.center_rows();
    let mut area = inner;
    let show_album = inner.width >= 70;
    // шапка колонок для списков треков
    if kind == Some(ViewKind::Tracks)
        && rows.iter().any(|r| matches!(r, Row::Item(_)))
        && area.height > 3
    {
        let w = area.width as usize;
        let (name_w, art_w, alb_w) = track_cols(w, 4, show_album);
        let mut spans = vec![
            Span::raw("   "),
            Span::styled(rpad("#", 3), Style::new().fg(th.faint())),
            Span::raw(" "),
            Span::styled(pad("Название", name_w), Style::new().fg(th.faint())),
            Span::raw("  "),
            Span::styled(pad("Артист", art_w), Style::new().fg(th.faint())),
        ];
        if show_album {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                pad("Альбом", alb_w),
                Style::new().fg(th.faint()),
            ));
        }
        spans.push(Span::styled("    ⏱", Style::new().fg(th.faint())));
        Line::from(spans).render(row(area, 0, 1), buf);
        area = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
    }

    let selectable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, Row::Item(_)))
        .map(|(i, _)| i)
        .collect();
    let sel = app.center_sel().min(selectable.len().saturating_sub(1));
    let sel_row = selectable.get(sel).copied();
    let h = area.height as usize;
    let scroll = if searching {
        app.search.scroll = scroll_for(app.search.scroll, sel_row, rows.len(), h);
        app.search.scroll
    } else if let Some(v) = app.stack.last_mut() {
        v.scroll = scroll_for(v.scroll, sel_row, rows.len(), h);
        v.scroll
    } else {
        0
    };

    for (n, r) in rows.iter().enumerate().skip(scroll).take(h) {
        let y = (n - scroll) as u16;
        let line = match r {
            Row::Header(s) => Line::from(Span::styled(
                format!(" {s}"),
                Style::new().fg(th.dim()).add_modifier(Modifier::BOLD),
            )),
            Row::Note(s) => Line::from(Span::styled(
                format!("   {}", trunc(s, area.width.saturating_sub(4) as usize)),
                Style::new().fg(th.dim()),
            )),
            Row::Item(item) => item_line(
                app,
                item,
                Some(n) == sel_row,
                focused,
                area.width as usize,
                show_album,
            ),
        };
        line.render(row(area, y, 1), buf);
    }
    scroll_marks(buf, area, scroll, h, rows.len(), &th);
}

fn scroll_marks(buf: &mut Buffer, area: Rect, scroll: usize, h: usize, total: usize, th: &Theme) {
    let faint = Style::new().fg(th.faint());
    if scroll > 0 {
        if let Some(c) = buf.cell_mut((area.right().saturating_sub(1), area.y)) {
            c.set_symbol("↑").set_style(faint);
        }
    }
    if scroll + h < total {
        if let Some(c) = buf.cell_mut((
            area.right().saturating_sub(1),
            area.bottom().saturating_sub(1),
        )) {
            c.set_symbol("↓").set_style(faint);
        }
    }
}

/// Ширины колонок: название, артист, альбом. `num_w` — колонка номера.
fn track_cols(w: usize, num_w: usize, album: bool) -> (usize, usize, usize) {
    let body = w.saturating_sub(3 + num_w + 7);
    if album {
        let name = body * 40 / 100;
        let art = body * 28 / 100;
        (name, art, body.saturating_sub(name + art + 4))
    } else {
        let name = body * 55 / 100;
        (name, body.saturating_sub(name + 2), 0)
    }
}

fn item_line(
    app: &App,
    item: &Item,
    selected: bool,
    focused: bool,
    width: usize,
    show_album: bool,
) -> Line<'static> {
    let th = &app.theme;
    let now_uri = app.st.track.as_ref().map(|t| t.uri.as_str());
    let hot = selected && focused;
    let marker = |is_now: bool| -> Span<'static> {
        if hot {
            Span::styled(
                " ❯ ",
                Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
            )
        } else if selected {
            Span::styled(" › ", Style::new().fg(th.faint()))
        } else if is_now {
            Span::styled(" ▶ ", Style::new().fg(th.accent()))
        } else {
            Span::raw("   ")
        }
    };
    let name_style = |is_now: bool| {
        if hot {
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
        } else if is_now {
            Style::new().fg(th.accent())
        } else {
            Style::new()
        }
    };

    let track_line = |t: &Track, num: Option<usize>| -> Line<'static> {
        let is_now = now_uri == Some(t.uri.as_str());
        let num_w = if num.is_some() { 4 } else { 0 };
        let (name_w, art_w, alb_w) = track_cols(width, num_w, show_album);
        let mut spans = vec![marker(is_now)];
        if let Some(n) = num {
            spans.push(Span::styled(
                rpad(&n.to_string(), 3),
                Style::new().fg(th.faint()),
            ));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(pad(&t.name, name_w), name_style(is_now)));
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            pad(&t.artists_joined(), art_w),
            Style::new().fg(th.dim()),
        ));
        if show_album {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                pad(&t.album, alb_w),
                Style::new().fg(th.faint()),
            ));
        }
        spans.push(Span::styled(
            rpad(&fmt_time(t.duration_ms), 6),
            Style::new().fg(th.faint()),
        ));
        Line::from(spans)
    };

    match item {
        Item::ListTrack(i) => app
            .view()
            .and_then(|v| v.tracks.get(*i))
            .map(|t| track_line(t, Some(i + 1)))
            .unwrap_or_default(),
        Item::QueueTrack(i) => app
            .st
            .up_next
            .get(*i)
            .map(|t| track_line(t, Some(i + 1)))
            .unwrap_or_default(),
        Item::LocalTrack(_) | Item::LikedTrack(_) | Item::SearchTrack(_) => app
            .item_track(item)
            .map(|t| track_line(t, None))
            .unwrap_or_default(),
        Item::ListColl(_) | Item::SearchColl(..) => {
            let Some(c) = app.item_coll(item) else {
                return Line::default();
            };
            let kind = match c.kind {
                CollectionKind::Album => "альбом",
                CollectionKind::Playlist => "плейлист",
                CollectionKind::Artist => "артист",
                CollectionKind::Liked => "♥",
            };
            let mut sub = c.subtitle.clone();
            if let Some(n) = c.total {
                if !sub.is_empty() {
                    sub.push_str(" · ");
                }
                sub.push_str(&format!("{n} тр."));
            }
            let body = width.saturating_sub(3 + 12);
            let name_w = body * 55 / 100;
            let sub_w = body.saturating_sub(name_w + 2);
            Line::from(vec![
                marker(false),
                Span::styled(pad(&c.name, name_w), name_style(false)),
                Span::raw("  "),
                Span::styled(pad(&sub, sub_w), Style::new().fg(th.dim())),
                Span::styled(rpad(kind, 12), Style::new().fg(th.faint())),
            ])
        }
        Item::Link(uri) => Line::from(vec![
            marker(false),
            Span::styled("играть ", name_style(false)),
            Span::styled(uri.clone(), Style::new().fg(th.dim())),
        ]),
        Item::Device(i) => {
            let Some(d) = app.view().and_then(|v| v.devices.get(*i)) else {
                return Line::default();
            };
            let kind = match d.kind.to_lowercase().as_str() {
                "computer" => "компьютер",
                "smartphone" => "телефон",
                "tablet" => "планшет",
                "speaker" => "колонка",
                "tv" => "телевизор",
                "avr" => "ресивер",
                "stb" => "приставка",
                "gameconsole" => "консоль",
                "audiodongle" | "castaudio" | "castvideo" => "cast",
                "automobile" => "машина",
                "smartwatch" => "часы",
                _ => "устройство",
            };
            let mut tags = vec![];
            if d.active {
                tags.push(Span::styled("▶ играет  ", Style::new().fg(th.accent())));
            }
            if d.this {
                tags.push(Span::styled("это sp  ", Style::new().fg(th.accent_soft())));
            }
            if d.restricted {
                tags.push(Span::styled(
                    "без управления  ",
                    Style::new().fg(th.faint()),
                ));
            }
            let vol = d.volume.map(|v| format!("vol {v:>3}%")).unwrap_or_default();
            let tags_w: usize = tags.iter().map(|s| s.width()).sum();
            let name_w = width.saturating_sub(3 + 12 + tags_w + 10);
            let mut spans = vec![
                marker(d.active),
                Span::styled(format!("{kind:<11} "), Style::new().fg(th.faint())),
                Span::styled(pad(&d.name, name_w), name_style(d.active)),
                Span::raw(" "),
            ];
            spans.extend(tags);
            spans.push(Span::styled(vol, Style::new().fg(th.faint())));
            Line::from(spans)
        }
        Item::Cmd(_) | Item::Lib(_) => Line::default(),
    }
}

// ---------- правая колонка ----------

fn draw_right(buf: &mut Buffer, rect: Rect, app: &mut App) {
    let th = app.theme;
    let block = panel(
        &th,
        vec![Span::styled(" Сейчас играет ", Style::new().fg(th.dim()))],
        false,
    );
    let inner = block.inner(rect);
    block.render(rect, buf);
    let Some(t) = app.st.track.clone() else {
        app.layout.big_cover = None;
        Paragraph::new(vec![
            Line::default(),
            Line::from(Span::styled(
                "  Ничего не играет",
                Style::new().fg(th.dim()),
            )),
        ])
        .render(inner, buf);
        return;
    };

    // квадратная обложка по ширине колонки, но оставляем место под текст
    let mut cols = inner.width.saturating_sub(2);
    let mut rows = cols / 2;
    let max_rows = inner.height.saturating_sub(9);
    if rows > max_rows {
        rows = max_rows;
        cols = rows * 2;
    }
    let mut y = 0;
    if rows >= 4 {
        app.layout.big_cover = Some((cols, rows));
        let x = inner.x + (inner.width - cols) / 2;
        draw_cover(
            buf,
            Rect::new(x, inner.y, cols, rows),
            app,
            (cols, rows),
            true,
        );
        y = rows + 1;
    } else {
        app.layout.big_cover = None;
    }
    let w = inner.width as usize - 2;
    let lines = vec![
        Line::from(Span::styled(
            format!(" {}", trunc(&t.name, w)),
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        )),
        Line::from(format!(" {}", trunc(&t.artists_joined(), w))),
        Line::from(Span::styled(
            format!(" {}", trunc(&t.album, w)),
            Style::new().fg(th.dim()),
        )),
    ];
    Paragraph::new(lines).render(row(inner, y, 3), buf);
    y += 4;
    if y >= inner.height {
        return;
    }
    let pane = row(inner, y, inner.height - y);
    let (label, extra) = match app.right {
        RightPane::Queue => ("Далее", format!(" · {}", app.st.up_next_total)),
        RightPane::Lyrics => ("Текст", String::new()),
    };
    Line::from(vec![
        Span::styled(
            format!(" {label}"),
            Style::new().fg(th.dim()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(extra, Style::new().fg(th.faint())),
        Span::styled("  ^T", Style::new().fg(th.faint())),
    ])
    .render(row(pane, 0, 1), buf);
    let body = Rect {
        y: pane.y + 1,
        height: pane.height.saturating_sub(1),
        ..pane
    };
    match app.right {
        RightPane::Lyrics => draw_lyrics(buf, body, app, false),
        RightPane::Queue => {
            let mut lines = vec![];
            for (i, t) in app.st.up_next.iter().take(body.height as usize).enumerate() {
                let nw = 4;
                let rest = w.saturating_sub(nw);
                let name_w = (t.name.width()).min(rest);
                let art_w = rest.saturating_sub(name_w + 3);
                let mut spans = vec![
                    Span::styled(rpad(&(i + 1).to_string(), 3), Style::new().fg(th.faint())),
                    Span::raw(" "),
                    Span::raw(trunc(&t.name, rest)),
                ];
                if art_w > 3 {
                    spans.push(Span::styled(" — ", Style::new().fg(th.faint())));
                    spans.push(Span::styled(
                        trunc(&t.artists_joined(), art_w),
                        Style::new().fg(th.dim()),
                    ));
                }
                lines.push(Line::from(spans));
            }
            if lines.is_empty() {
                let msg = match &app.st.remote {
                    Some(who) => format!(" очередью управляет {who}"),
                    None => " очередь пуста".to_string(),
                };
                lines.push(Line::from(Span::styled(msg, Style::new().fg(th.faint()))));
            }
            Paragraph::new(lines).render(body, buf);
        }
    }
}

fn draw_cover(buf: &mut Buffer, rect: Rect, app: &App, size: (u16, u16), big: bool) {
    let th = &app.theme;
    let url = app.st.track.as_ref().and_then(|t| {
        if big {
            t.cover.clone().or(t.cover_small.clone())
        } else {
            t.cover_small.clone().or(t.cover.clone())
        }
    });
    if let Some(Some(cover)) = url
        .as_deref()
        .and_then(|u| app.covers.get(u, size.0, size.1))
    {
        cover.render(rect, buf, th);
        return;
    }
    let style = Style::new().fg(th.faint());
    for y in 0..rect.height {
        for x in 0..rect.width {
            if let Some(c) = buf.cell_mut((rect.x + x, rect.y + y)) {
                c.set_symbol("░").set_style(style);
            }
        }
    }
    if rect.height > 2 && rect.width > 4 {
        if let Some(c) = buf.cell_mut((rect.x + rect.width / 2, rect.y + rect.height / 2)) {
            c.set_symbol("♪").set_style(Style::new().fg(th.dim()));
        }
    }
}

// ---------- текст песни ----------

fn draw_lyrics(buf: &mut Buffer, rect: Rect, app: &App, center: bool) {
    let th = &app.theme;
    if rect.height == 0 {
        return;
    }
    let w = rect.width as usize;
    let note = |s: &str| Line::from(Span::styled(format!(" {s}"), Style::new().fg(th.faint())));
    let lines: Vec<Line> = match &app.lyrics {
        LyricsState::Off | LyricsState::Loading(_) => {
            vec![note(&format!("{} ищу текст…", spinner(app)))]
        }
        LyricsState::Ready(_, None) => vec![note("текст не найден")],
        LyricsState::Ready(_, Some(l)) if !l.synced.is_empty() => {
            let pos = app.st.position_now() + 250;
            let cur = l.synced.iter().rposition(|x| x.ms <= pos);
            let h = rect.height as usize;
            // текущая строка — примерно посередине
            let start = cur
                .unwrap_or(0)
                .saturating_sub(h / 2 - (h > 1) as usize * 0);
            l.synced
                .iter()
                .enumerate()
                .skip(start)
                .take(h)
                .map(|(i, x)| {
                    let text = if x.text.is_empty() {
                        "♪".to_string()
                    } else {
                        x.text.clone()
                    };
                    let text = trunc(&text, w.saturating_sub(2));
                    let text = if center {
                        let pad_l = (w.saturating_sub(text.width())) / 2;
                        format!("{}{text}", " ".repeat(pad_l))
                    } else {
                        format!(" {text}")
                    };
                    let style = match Some(i).cmp(&cur) {
                        std::cmp::Ordering::Equal => {
                            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
                        }
                        std::cmp::Ordering::Less => Style::new().fg(th.faint()),
                        std::cmp::Ordering::Greater => Style::new().fg(th.dim()),
                    };
                    Line::from(Span::styled(text, style))
                })
                .collect()
        }
        LyricsState::Ready(_, Some(l)) => {
            let mut v = vec![note("без синхронизации")];
            v.extend(
                l.plain
                    .as_deref()
                    .unwrap_or_default()
                    .lines()
                    .take(rect.height as usize)
                    .map(|s| {
                        Line::from(Span::styled(
                            format!(" {}", trunc(s, w - 2)),
                            Style::new().fg(th.dim()),
                        ))
                    }),
            );
            v
        }
    };
    Paragraph::new(lines).render(rect, buf);
}

// ---------- плеер ----------

fn draw_bar(buf: &mut Buffer, rect: Rect, app: &mut App, with_cover: bool) {
    let th = app.theme;
    let st = app.st.clone();
    let status: Span = match (&st.conn, &st.track) {
        (Conn::Connecting, _) => Span::styled(
            format!(" {} подключение ", spinner(app)),
            Style::new().fg(th.dim()),
        ),
        (Conn::NeedLogin, _) => Span::styled(" нужен вход ", Style::new().fg(th.warn())),
        (Conn::Error(_), _) => Span::styled(" нет связи ", Style::new().fg(th.error())),
        (_, None) => Span::styled(
            " sp ",
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ),
        (_, Some(_)) if st.loading => Span::styled(
            format!(" {} загрузка ", spinner(app)),
            Style::new().fg(th.dim()),
        ),
        (_, Some(_)) if st.playing => Span::styled(
            " ▶ играет ",
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ),
        (_, Some(_)) => Span::styled(" ❚❚ пауза ", Style::new().fg(th.dim())),
    };
    let mut right = vec![];
    if let Some(ctx) = &st.context {
        right.push(Span::styled(
            format!(" {} ", trunc(ctx, 32)),
            Style::new().fg(th.dim()),
        ));
    }
    if st.up_next_total > 0 {
        right.push(Span::styled(
            format!("· дальше {} ", st.up_next_total),
            Style::new().fg(th.faint()),
        ));
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(th.accent_soft()))
        .title(Line::from(status))
        .title(Line::from(right).right_aligned());
    let inner = block.inner(rect);
    block.render(rect, buf);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let cover_rows = inner.height;
    let cover_cols = cover_rows * 2;
    let show_cover = with_cover && st.track.is_some() && inner.width >= 60 && inner.height >= 3;
    let content = if show_cover {
        app.layout.small_cover = Some((cover_cols, cover_rows));
        draw_cover(
            buf,
            Rect::new(inner.x + 1, inner.y, cover_cols, cover_rows),
            app,
            (cover_cols, cover_rows),
            false,
        );
        Rect {
            x: inner.x + cover_cols + 3,
            y: inner.y,
            width: inner.width.saturating_sub(cover_cols + 4),
            height: inner.height,
        }
    } else {
        app.layout.small_cover = None;
        Rect {
            x: inner.x + 1,
            width: inner.width.saturating_sub(2),
            ..inner
        }
    };

    let Some(t) = &st.track else {
        let (title, hint) = match &st.conn {
            Conn::NeedLogin => (
                "Нужно войти в Spotify".to_string(),
                "набери /login".to_string(),
            ),
            Conn::Error(e) => ("Нет связи со Spotify".to_string(), e.clone()),
            Conn::Connecting => ("Подключаюсь к Spotify…".to_string(), String::new()),
            Conn::Online => (
                "Ничего не играет".to_string(),
                "выбери трек и нажми enter".into(),
            ),
        };
        Paragraph::new(vec![
            Line::from(Span::styled(
                title,
                Style::new().add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                trunc(&hint, content.width as usize),
                Style::new().fg(th.dim()),
            )),
        ])
        .render(content, buf);
        if content.height >= 4 {
            draw_spectrum(buf, row(content, content.height - 2, 2), app);
        }
        return;
    };

    let icons = icon_spans(&th, &st);
    let icons_w: usize = icons.iter().map(|s| s.width()).sum();
    let cw = content.width as usize;
    let compact = content.height < 5;
    // строка 0: название (и артист в компактном режиме) + значки
    let title_w = cw.saturating_sub(icons_w + 1);
    let mut l0 = vec![];
    if compact {
        let nw = t.name.width().min(title_w);
        l0.push(Span::styled(
            trunc(&t.name, nw),
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ));
        let rest = title_w.saturating_sub(nw);
        l0.push(Span::styled(
            pad(&format!(" — {}", t.artists_joined()), rest),
            Style::new().fg(th.dim()),
        ));
    } else {
        l0.push(Span::styled(
            pad(&t.name, title_w),
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ));
    }
    l0.push(Span::raw(" "));
    l0.extend(icons);
    Line::from(l0).render(row(content, 0, 1), buf);

    if compact {
        if content.height >= 3 {
            draw_spectrum(buf, row(content, 1, content.height - 2), app);
        }
    } else {
        let artists = t.artists_joined();
        let aw = artists.width().min(cw);
        let mut l1 = vec![Span::raw(trunc(&artists, cw))];
        if !t.album.is_empty() && aw + 4 < cw {
            l1.push(Span::styled(" · ", Style::new().fg(th.faint())));
            l1.push(Span::styled(
                trunc(&t.album, cw - aw - 3),
                Style::new().fg(th.dim()),
            ));
        }
        Line::from(l1).render(row(content, 1, 1), buf);
        draw_spectrum(buf, row(content, 2, content.height - 3), app);
    }
    let geom = draw_progress(buf, row(content, content.height - 1, 1), app, t);
    app.layout.progress = geom;
}

fn icon_spans(th: &Theme, st: &PlayerState) -> Vec<Span<'static>> {
    let on = Style::new().fg(th.accent());
    let off = Style::new().fg(th.faint());
    let eq_on = st.eq.gains.iter().any(|g| g.abs() > 0.01);
    let mut v = vec![
        Span::styled(if st.vocal_cut > 0 { "VOX " } else { "" }, on),
        Span::styled("EQ", if eq_on { on } else { off }),
        Span::raw(" "),
        Span::styled("⇄", if st.shuffle { on } else { off }),
        Span::raw(" "),
    ];
    v.push(match st.repeat {
        Repeat::Off => Span::styled("↻ ", off),
        Repeat::All => Span::styled("↻ ", on),
        Repeat::One => Span::styled("↻¹", on),
    });
    v.push(Span::raw(" "));
    v.push(match st.liked {
        Some(true) => Span::styled("♥", on),
        Some(false) => Span::styled("♡", off),
        None => Span::styled(" ", off),
    });
    v
}

fn draw_spectrum(buf: &mut Buffer, rect: Rect, app: &App) {
    let th = &app.theme;
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let bands = &app.spectrum;
    let rows = rect.height as usize;
    let levels = rows * 8;
    let w = rect.width as usize;
    for x in 0..w {
        let v = if bands.is_empty() {
            0.0
        } else {
            let pos = x as f32 / (w.max(2) - 1) as f32 * (bands.len() - 1) as f32;
            let i = pos.floor() as usize;
            let frac = pos - i as f32;
            let a = bands[i] as f32;
            let b = bands[(i + 1).min(bands.len() - 1)] as f32;
            (a + (b - a) * frac) / 255.0
        };
        let h = (v * levels as f32).round() as usize;
        for r in 0..rows {
            let from_bottom = rows - 1 - r;
            let lvl = h.saturating_sub(from_bottom * 8).min(8);
            let (sym, color) = if lvl == 0 {
                if from_bottom == 0 {
                    ("▁", th.faint())
                } else {
                    (" ", th.faint())
                }
            } else {
                let color = if r == 0 && rows > 1 {
                    th.accent_hi()
                } else {
                    th.accent()
                };
                (BLOCKS[lvl], color)
            };
            if let Some(c) = buf.cell_mut((rect.x + x as u16, rect.y + r as u16)) {
                c.set_symbol(sym).set_style(Style::new().fg(color));
            }
        }
    }
}

/// Рисует строку прогресса и возвращает геометрию полосы (x, y, ширина) для мыши.
fn draw_progress(buf: &mut Buffer, rect: Rect, app: &App, t: &Track) -> Option<(u16, u16, u16)> {
    let th = &app.theme;
    let st = &app.st;
    let pos = app.display_pos();
    let seeking = app.seek.is_some();
    let dur = t.duration_ms.max(1);
    let icon = if st.loading {
        Span::styled(spinner(app), Style::new().fg(th.dim()))
    } else if st.playing {
        Span::styled("▶", Style::new().fg(th.accent()))
    } else {
        Span::styled("❚❚", Style::new().fg(th.dim()))
    };
    // пока перематываем — время акцентом
    let time_style = if seeking {
        Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let left = vec![
        icon,
        Span::raw(" "),
        Span::styled(fmt_time(pos), time_style),
        Span::raw(" "),
    ];
    let right = vec![
        Span::raw(" "),
        Span::styled(fmt_time(dur), Style::new().fg(th.dim())),
        Span::styled(
            format!("   vol {:>3}%", st.volume),
            Style::new().fg(th.faint()),
        ),
    ];
    let lw: usize = left.iter().map(|s| s.width()).sum();
    let rw: usize = right.iter().map(|s| s.width()).sum();
    let bar_w = (rect.width as usize).saturating_sub(lw + rw);
    let filled =
        (((pos as f64 / dur as f64) * bar_w as f64).round() as usize).min(bar_w.saturating_sub(1));
    let mut spans = left;
    if bar_w > 0 {
        spans.push(Span::styled(
            "━".repeat(filled),
            Style::new().fg(th.accent()),
        ));
        spans.push(Span::styled(
            if seeking { "◆" } else { "●" },
            Style::new().fg(th.accent_hi()),
        ));
        spans.push(Span::styled(
            "─".repeat(bar_w - filled - 1),
            Style::new().fg(th.faint()),
        ));
    }
    spans.extend(right);
    Line::from(spans).render(rect, buf);
    (bar_w > 1).then_some((rect.x + lw as u16, rect.y, bar_w as u16))
}

// ---------- ввод, команды, подсказки ----------

fn draw_input(buf: &mut Buffer, rect: Rect, app: &App) -> (u16, u16) {
    let th = &app.theme;
    let prompt = Span::styled(
        " › ",
        Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
    );
    let text = app.input.text();
    let line = if text.is_empty() {
        Line::from(vec![
            prompt,
            Span::styled(
                "найди трек, альбом, артиста · / команды",
                Style::new().fg(th.faint()),
            ),
        ])
    } else if text.starts_with('/') {
        Line::from(vec![
            prompt,
            Span::styled(text.to_string(), Style::new().fg(th.accent())),
        ])
    } else {
        Line::from(vec![prompt, Span::raw(text.to_string())])
    };
    line.render(rect, buf);
    let x = (rect.x + 3 + app.input.cursor_col()).min(rect.right().saturating_sub(1));
    (x, rect.y)
}

fn draw_commands(buf: &mut Buffer, over: Rect, app: &App) {
    let th = &app.theme;
    let rows = app.cmd_rows();
    let n = rows.len().max(1) as u16;
    let h = (n.min(12) + 2).min(over.height);
    let w = over.width.min(72);
    let area = Rect::new(over.x, over.bottom().saturating_sub(h), w, h);
    Clear.render(area, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(th.accent_soft()))
        .title(Line::from(Span::styled(
            " Команды ",
            Style::new().fg(th.dim()),
        )));
    let inner = block.inner(area);
    block.render(area, buf);
    if rows.is_empty() {
        Line::from(Span::styled(
            " нет такой команды",
            Style::new().fg(th.faint()),
        ))
        .render(inner, buf);
        return;
    }
    let sel = app.cmd_sel.min(rows.len() - 1);
    let hgt = inner.height as usize;
    let scroll = if sel >= hgt { sel + 1 - hgt } else { 0 };
    for (i, r) in rows.iter().enumerate().skip(scroll).take(hgt) {
        let Row::Item(Item::Cmd(ci)) = r else {
            continue;
        };
        let c = &COMMANDS[*ci];
        let selected = i == sel;
        let st = if selected {
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(th.accent_soft())
        };
        Line::from(vec![
            Span::styled(
                if selected { " ❯ " } else { "   " },
                Style::new().fg(th.accent()),
            ),
            Span::styled(format!("/{:<10}", c.name), st),
            Span::styled(format!("{:<16}", c.args), Style::new().fg(th.faint())),
            Span::styled(
                trunc(c.help, (inner.width as usize).saturating_sub(30)),
                Style::new().fg(th.dim()),
            ),
        ])
        .render(row(inner, (i - scroll) as u16, 1), buf);
    }
}

fn draw_footer(buf: &mut Buffer, rect: Rect, app: &App) {
    let th = &app.theme;
    let left: Line = if let Some((text, level, _)) = &app.flash {
        let color = match level {
            NoticeLevel::Info => th.accent(),
            NoticeLevel::Warn => th.warn(),
            NoticeLevel::Error => th.error(),
        };
        Line::from(Span::styled(
            format!(
                "   {}",
                trunc(text, (rect.width as usize).saturating_sub(4))
            ),
            Style::new().fg(color),
        ))
    } else {
        let hints: &[(&str, &str)] = if app.cmd_open() {
            &[
                ("enter", "выбрать"),
                ("tab", "дополнить"),
                ("esc", "закрыть"),
            ]
        } else if app.searching() {
            &[
                ("↑↓", "выбор"),
                ("enter", "играть"),
                ("tab", "в очередь"),
                ("→", "открыть"),
                ("esc", "назад"),
            ]
        } else if app.view().is_some_and(|v| v.kind == ViewKind::Devices)
            && app.focus == Focus::List
        {
            &[
                ("↑↓", "выбор"),
                ("enter", "перенести музыку сюда"),
                ("esc", "назад"),
            ]
        } else if app.view().is_some_and(|v| v.kind == ViewKind::Eq) && app.focus == Focus::List {
            &[
                ("← →", "полоса"),
                ("↑ ↓", "усиление"),
                ("tab", "пресет"),
                ("esc", "назад"),
            ]
        } else if app.focus == Focus::Library {
            &[
                ("↑↓", "выбор"),
                ("enter", "открыть"),
                ("→", "к списку"),
                ("tab", "в очередь"),
                ("␣", "пауза"),
            ]
        } else {
            &[
                ("␣", "пауза"),
                ("enter", "играть"),
                ("tab", "в очередь"),
                ("← →", "назад/открыть"),
                ("⇧←→ ⇧↑↓", "перемотка"),
                ("^N ^P", "трек"),
                ("+ −", "громкость"),
                ("^T", "текст"),
                ("/", "команды"),
            ]
        };
        let mut spans = vec![Span::raw("   ")];
        let mut used = 3;
        for (i, (k, v)) in hints.iter().enumerate() {
            let sep = if i > 0 { 3 } else { 0 };
            let w = sep + k.width() + 1 + v.width();
            if used + w > rect.width as usize {
                break;
            }
            used += w;
            if i > 0 {
                spans.push(Span::styled(" · ", Style::new().fg(th.faint())));
            }
            spans.push(Span::styled(*k, Style::new().fg(th.dim())));
            spans.push(Span::styled(format!(" {v}"), Style::new().fg(th.faint())));
        }
        Line::from(spans)
    };
    left.render(rect, buf);
}

// ---------- тексты ----------

pub fn status_text(st: &PlayerState) -> String {
    let Some(t) = &st.track else {
        return "ничего не играет".into();
    };
    format!(
        "{} {} — {} · {} / {} · громкость {}%",
        if st.playing { "▶" } else { "❚❚" },
        t.name,
        t.artists_joined(),
        fmt_time(st.position_now()),
        fmt_time(t.duration_ms),
        st.volume
    )
}

pub fn help_lines(th: &Theme) -> Vec<Line<'static>> {
    let key = |k: &str, v: &str| {
        Line::from(vec![
            Span::styled(format!("   {k:<16}"), Style::new().fg(th.accent_soft())),
            Span::styled(v.to_string(), Style::new().fg(th.dim())),
        ])
    };
    let head = |s: &str| {
        Line::from(Span::styled(
            format!(" {s}"),
            Style::new().add_modifier(Modifier::BOLD),
        ))
    };
    let mut v = vec![
        head("Плеер"),
        key("␣", "пауза / продолжить (когда строка пуста)"),
        key("⇧← ⇧→", "перемотка; держи — шаг растёт 5 → 60 с"),
        key("⇧↑ ⇧↓", "по строкам текста (без текста — ±30 с)"),
        key(
            "мышь",
            "клик и перетаскивание по прогрессу, колёсико над плеером",
        ),
        key("/seek", "1:23 · +30 · -10 · 50%"),
        key("+ −", "громкость"),
        key("^N ^P", "следующий / предыдущий трек"),
        key("^L ^S ^R", "лайк · перемешивание · повтор"),
        key("^T", "текст песни"),
        key("^V", "визуализатор: tab или 1–7 — режим, 7 — караоке"),
        key("v  ↑↓", "в караоке: убрать голос / сколько оставить"),
        head("Навигация"),
        key("↑ ↓  PgUp PgDn", "выбор"),
        key("enter", "играть трек / открыть альбом, плейлист"),
        key("tab", "в очередь"),
        key("→", "открыть (у трека — его альбом)"),
        key("← esc", "назад; из корня — в библиотеку"),
        key("⇧tab", "библиотека ↔ список"),
        key("печатай", "поиск: открытый список, любимые, Spotify"),
        key("^C", "очистить строку, на пустой — выйти"),
        head("Команды"),
    ];
    v.extend(
        COMMANDS
            .iter()
            .map(|c| key(&format!("/{} {}", c.name, c.args), c.help)),
    );
    v
}

// ---------- эквалайзер ----------

fn draw_eq(buf: &mut Buffer, area: Rect, app: &App) {
    use sp_proto::EQ_BANDS_HZ;
    let th = &app.theme;
    let eq = &app.st.eq;
    let max_db = sp_engine::eq::MAX_DB;
    let mut gains = eq.gains.clone();
    gains.resize(EQ_BANDS_HZ.len(), 0.0);

    // пресеты строкой сверху
    let mut spans = vec![Span::styled(" пресет ", Style::new().fg(th.faint()))];
    for (name, _) in sp_engine::eq::PRESETS {
        let style = if *name == eq.name {
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(th.dim())
        };
        spans.push(Span::styled(format!("{name}  "), style));
    }
    if eq.name == "custom" {
        spans.push(Span::styled(
            "своё",
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
        ));
    }
    Paragraph::new(Line::from(spans))
        .wrap(ratatui::widgets::Wrap { trim: true })
        .render(row(area, 0, 2), buf);

    if area.height < 10 {
        return;
    }
    let top = area.y + 3;
    let track_h = (area.height - 7).min(25);
    let mid = top + track_h / 2;
    let scale_w = 6u16;
    let col_w = ((area.width.saturating_sub(scale_w + 2)) / EQ_BANDS_HZ.len() as u16).max(6);
    let half = (track_h / 2).max(1) as f32;

    // шкала
    for (label, y) in [
        (format!("+{max_db:.0}"), top),
        ("0".to_string(), mid),
        (format!("-{max_db:.0}"), top + track_h - 1),
    ] {
        Line::from(Span::styled(
            format!("{label:>4} "),
            Style::new().fg(th.faint()),
        ))
        .render(Rect::new(area.x, y, scale_w, 1), buf);
    }

    for (i, hz) in EQ_BANDS_HZ.iter().enumerate() {
        let selected = i == app.eq_band;
        let cx = area.x + scale_w + i as u16 * col_w + col_w / 2;
        let g = gains[i];
        let level = (g / max_db * half).round() as i32; // строк от нуля
        let fill = if selected {
            th.accent()
        } else {
            th.accent_soft()
        };
        for y in top..top + track_h {
            let dy = mid as i32 - y as i32; // >0 — выше нуля
            let filled = level > 0 && dy > 0 && dy <= level || level < 0 && dy < 0 && dy >= level;
            if filled {
                for x in cx.saturating_sub(1)..=cx + 1 {
                    set_cell(buf, x, y, "█", Style::new().fg(fill));
                }
            } else {
                let sym = if y == mid { "┼" } else { "│" };
                set_cell(buf, cx, y, sym, Style::new().fg(th.faint()));
            }
        }
        let knob_y = (mid as i32 - level).clamp(top as i32, (top + track_h - 1) as i32) as u16;
        let knob = Style::new()
            .fg(if selected {
                th.accent_hi()
            } else {
                th.accent()
            })
            .add_modifier(Modifier::BOLD);
        set_cell(buf, cx, knob_y, if selected { "◆" } else { "●" }, knob);

        let label = if *hz >= 1000 {
            format!("{} кГц", hz / 1000)
        } else {
            format!("{hz} Гц")
        };
        let value = format!("{g:+.0} дБ");
        let style = if selected {
            Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(th.dim())
        };
        for (text, y, st) in [
            (label, top + track_h + 1, style),
            (value, top + track_h + 2, Style::new().fg(th.faint())),
        ] {
            let w = text.width() as u16;
            let x = cx.saturating_sub(w / 2);
            Line::from(Span::styled(text, st)).render(Rect::new(x, y, w.min(col_w), 1), buf);
        }
    }
}

fn set_cell(buf: &mut Buffer, x: u16, y: u16, sym: &str, style: Style) {
    if let Some(c) = buf.cell_mut((x, y)) {
        c.set_symbol(sym).set_style(style);
    }
}
