//! Полноэкранный визуализатор: полосы, осциллограф, водопад, обложка, звёзды, частицы, караоке.
//!
//! Удары бочки ловим по энергии баса в спектре: на них разгоняются звёзды,
//! разлетаются частицы обложки и вспыхивают пики.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use sp_proto::{LyricLine, fmt_time};
use unicode_width::UnicodeWidthStr;

use super::bigtext::{self, BigFont};
use super::theme::{Rgb, Theme, mix};
use super::view::trunc;
use super::{App, LyricsState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VizMode {
    Bars,
    Scope,
    Waterfall,
    Cover,
    Stars,
    Particles,
    Karaoke,
}

pub const MODES: [VizMode; 7] = [
    VizMode::Bars,
    VizMode::Scope,
    VizMode::Waterfall,
    VizMode::Cover,
    VizMode::Stars,
    VizMode::Particles,
    VizMode::Karaoke,
];

impl VizMode {
    pub fn title(self) -> &'static str {
        match self {
            VizMode::Bars => "Полосы",
            VizMode::Scope => "Осциллограф",
            VizMode::Waterfall => "Водопад",
            VizMode::Cover => "Обложка",
            VizMode::Stars => "Звёзды",
            VizMode::Particles => "Частицы",
            VizMode::Karaoke => "Караоке",
        }
    }

    fn index(self) -> usize {
        MODES.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn next(self) -> Self {
        MODES[(self.index() + 1) % MODES.len()]
    }

    pub fn prev(self) -> Self {
        MODES[(self.index() + MODES.len() - 1) % MODES.len()]
    }

    /// Режимы, которым нужен текст песни.
    pub fn wants_lyrics(self) -> bool {
        matches!(self, VizMode::Cover | VizMode::Karaoke)
    }

    /// Режимы, которым нужна большая обложка.
    pub fn wants_cover(self) -> bool {
        matches!(self, VizMode::Cover | VizMode::Particles)
    }
}

#[derive(Clone, Copy)]
struct Star {
    x: f32,
    y: f32,
    z: f32,
}

/// Простой xorshift: случайность для звёзд и частиц без лишних зависимостей.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn hash01(a: u32, b: u32) -> f32 {
    let mut h = a.wrapping_mul(0x9E37_79B1) ^ b.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65535.0
}

pub struct Viz {
    pub mode: VizMode,
    pub wave: Vec<i8>,
    /// Кадры спектра для водопада, новые — первыми.
    pub history: VecDeque<Vec<u8>>,
    peaks: Vec<f32>,
    scope_gain: f32,
    stars: Vec<Star>,
    rng: Rng,
    started: Instant,
    last_frame: Instant,
    /// Энергия баса 0..1 и её среднее.
    bass: f32,
    bass_avg: f32,
    /// Вспышка удара 1 → 0.
    pub kick: f32,
    last_kick: Instant,
    explode: f32,
}

const HISTORY: usize = 240;

impl Viz {
    pub fn new(mode: VizMode) -> Self {
        let now = Instant::now();
        Self {
            mode,
            wave: vec![],
            history: VecDeque::new(),
            peaks: vec![],
            scope_gain: 1.0,
            stars: vec![],
            rng: Rng(0x2545_F491_4F6C_DD1D),
            started: now,
            last_frame: now,
            bass: 0.0,
            bass_avg: 0.0,
            kick: 0.0,
            last_kick: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            explode: 0.0,
        }
    }

    pub fn on_spectrum(&mut self, bands: &[u8]) {
        self.history.push_front(bands.to_vec());
        self.history.truncate(HISTORY);
        // удар бочки: бас резко выше своего среднего
        let n = bands.len().min(6).max(1);
        let bass = bands.iter().take(n).map(|v| *v as f32).sum::<f32>() / (n as f32 * 255.0);
        self.bass = bass;
        if bass > self.bass_avg * 1.22 + 0.04
            && bass > 0.3
            && self.last_kick.elapsed() > Duration::from_millis(220)
        {
            self.kick = 1.0;
            self.last_kick = Instant::now();
        }
        self.bass_avg = self.bass_avg * 0.93 + bass * 0.07;
    }

    pub fn on_wave(&mut self, w: Vec<i8>) {
        self.wave = w;
    }

    /// Звук затих: постепенно гасим волну и водопад.
    pub fn on_silence(&mut self) {
        for v in self.wave.iter_mut() {
            *v = (*v as f32 * 0.7) as i8;
        }
        self.bass *= 0.8;
        if self
            .history
            .front()
            .is_some_and(|f| f.iter().any(|v| *v > 0))
        {
            let faded: Vec<u8> = self.history[0]
                .iter()
                .map(|v| (*v as f32 * 0.8) as u8)
                .collect();
            self.history.push_front(faded);
            self.history.truncate(HISTORY);
        }
    }

    /// Шаг анимации: возвращает прошедшее время, гасит вспышку удара.
    fn step(&mut self) -> f32 {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        self.kick *= (-dt * 5.0).exp();
        dt
    }
}

/// Значение спектра в точке `x` из `w` (линейная интерполяция полос), 0..1.
fn band_at(bands: &[u8], x: usize, w: usize) -> f32 {
    if bands.is_empty() {
        return 0.0;
    }
    let pos = x as f32 / (w.max(2) - 1) as f32 * (bands.len() - 1) as f32;
    let i = pos.floor() as usize;
    let frac = pos - i as f32;
    let a = bands[i] as f32;
    let b = bands[(i + 1).min(bands.len() - 1)] as f32;
    (a + (b - a) * frac) / 255.0
}

fn set(buf: &mut Buffer, x: u16, y: u16, sym: &str, style: Style) {
    if let Some(c) = buf.cell_mut((x, y)) {
        c.set_symbol(sym).set_style(style);
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [canvas, _, overlay] = Layout::vertical([
        Constraint::Min(4),
        Constraint::Length(1),
        Constraint::Length(2),
    ])
    .areas(area);
    let mode = app.viz.as_ref().map_or(VizMode::Bars, |v| v.mode);
    app.layout.small_cover = None;
    if !mode.wants_cover() {
        app.layout.big_cover = None;
    }
    let buf = f.buffer_mut();
    match mode {
        VizMode::Bars => draw_bars(buf, canvas, app),
        VizMode::Scope => draw_scope(buf, canvas, app),
        VizMode::Waterfall => draw_waterfall(buf, canvas, app),
        VizMode::Cover => draw_cover_mode(buf, canvas, app),
        VizMode::Stars => draw_stars(buf, canvas, app),
        VizMode::Particles => draw_particles(buf, canvas, app),
        VizMode::Karaoke => draw_karaoke(buf, canvas, app),
    }
    app.layout.player = Some(area);
    app.layout.library = None;
    app.layout.progress = draw_overlay(buf, overlay, app, mode);
}

// ---------- полосы ----------

fn draw_bars(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    let bands = app.spectrum.clone();
    let (bar_w, gap) = if area.width >= 72 {
        (2u16, 1u16)
    } else {
        (1, 0)
    };
    let count = (area.width / (bar_w + gap)).max(1) as usize;
    let used = count as u16 * (bar_w + gap) - gap;
    let x0 = area.x + (area.width.saturating_sub(used)) / 2;
    // линия отражения ниже середины: столбикам больше места вверх
    let up_h = (area.height as f32 * 0.68) as u16;
    let mid = area.y + up_h;
    let down_h = area.bottom().saturating_sub(mid + 1);

    let Some(viz) = app.viz.as_mut() else { return };
    viz.step();
    let kick = viz.kick;
    if viz.peaks.len() != count {
        viz.peaks = vec![0.0; count];
    }
    const EIGHTHS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    for i in 0..count {
        let v = band_at(&bands, i, count).powf(1.15);
        let peak = &mut viz.peaks[i];
        *peak = (*peak - 0.012).max(v);
        let x = x0 + i as u16 * (bar_w + gap);
        let h8 = (v * up_h as f32 * 8.0).round() as u16;
        for r in 0..up_h {
            // r = 0 — нижняя строка над линией
            let lvl = h8.saturating_sub(r * 8).min(8) as usize;
            if lvl == 0 {
                continue;
            }
            let t = r as f32 / up_h.max(1) as f32;
            let hot = mix(th.accent, Rgb(255, 255, 255), 0.6);
            let color = th.c(mix(mix(th.accent, hot, t), Rgb(255, 255, 255), kick * 0.25));
            for dx in 0..bar_w {
                set(
                    buf,
                    x + dx,
                    mid - 1 - r,
                    EIGHTHS[lvl],
                    Style::new().fg(color),
                );
            }
        }
        let pr = (*peak * up_h as f32).round() as u16;
        if pr > 0 && pr <= up_h && pr * 8 > h8 {
            for dx in 0..bar_w {
                set(buf, x + dx, mid - pr, "▔", Style::new().fg(th.accent_hi()));
            }
        }
        // отражение: короче и тусклее
        let rh = (v * down_h as f32 * 0.55 * 2.0).round() as u16;
        let dim = th.c(mix(th.accent, Rgb(20, 20, 24), 0.62));
        for r in 0..down_h {
            let sym = match rh.saturating_sub(r * 2).min(2) {
                0 => continue,
                1 => "▀",
                _ => "█",
            };
            for dx in 0..bar_w {
                set(buf, x + dx, mid + 1 + r, sym, Style::new().fg(dim));
            }
        }
    }
    let floor = Style::new().fg(th.c(mix(th.accent, Rgb(90, 90, 90), 1.0 - kick * 0.8)));
    for x in area.x..area.right() {
        set(buf, x, mid, "─", floor);
    }
}

// ---------- Брайль ----------

/// Бит точки Брайля для позиции (x 0..2, y 0..4) внутри ячейки.
fn braille_bit(x: usize, y: usize) -> u8 {
    match (x, y) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (0, 3) => 0x40,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        _ => 0x80,
    }
}

/// Холст из точек Брайля: 2×4 точки на ячейку, у каждой ячейки своя яркость.
struct Braille {
    w: usize,
    h: usize,
    bits: Vec<u8>,
    level: Vec<f32>,
}

impl Braille {
    fn new(area: Rect) -> Self {
        let n = area.width as usize * area.height as usize;
        Self {
            w: area.width as usize,
            h: area.height as usize,
            bits: vec![0; n],
            level: vec![0.0; n],
        }
    }

    fn put(&mut self, px: i32, py: i32, level: f32) {
        if px < 0 || py < 0 || px as usize >= self.w * 2 || py as usize >= self.h * 4 {
            return;
        }
        let (px, py) = (px as usize, py as usize);
        let i = (py / 4) * self.w + px / 2;
        self.bits[i] |= braille_bit(px % 2, py % 4);
        self.level[i] = self.level[i].max(level);
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, level: f32) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as i32;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            self.put(
                (x0 + (x1 - x0) * t).round() as i32,
                (y0 + (y1 - y0) * t).round() as i32,
                level,
            );
        }
    }

    fn render(&self, buf: &mut Buffer, area: Rect, color: impl Fn(f32) -> Color) {
        for cy in 0..self.h {
            for cx in 0..self.w {
                let i = cy * self.w + cx;
                if self.bits[i] == 0 {
                    continue;
                }
                let sym = char::from_u32(0x2800 + self.bits[i] as u32)
                    .unwrap_or(' ')
                    .to_string();
                set(
                    buf,
                    area.x + cx as u16,
                    area.y + cy as u16,
                    &sym,
                    Style::new().fg(color(self.level[i])),
                );
            }
        }
    }
}

// ---------- осциллограф ----------

/// Окно сэмплов, начинающееся с перехода через ноль снизу вверх — картинка не дрожит.
pub fn triggered(wave: &[i8], len: usize) -> &[i8] {
    if wave.len() <= len {
        return wave;
    }
    let search = wave.len() - len;
    let start = (1..search)
        .find(|&i| wave[i - 1] < 0 && wave[i] >= 0)
        .unwrap_or(0);
    &wave[start..start + len]
}

fn draw_scope(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(viz) = app.viz.as_mut() else { return };
    viz.step();
    let (pw, ph) = (area.width as usize * 2, area.height as usize * 4);
    let mut canvas = Braille::new(area);
    let samples = triggered(&viz.wave, 256);
    let peak = samples
        .iter()
        .map(|v| (*v as i32).unsigned_abs())
        .max()
        .unwrap_or(0) as f32
        / 127.0;
    let target = 0.85 / peak.max(0.05);
    viz.scope_gain += (target - viz.scope_gain) * 0.15;
    let gain = viz.scope_gain;
    let mid = ph as f32 / 2.0;

    let mut prev: Option<(f32, f32)> = None;
    for px in 0..pw {
        let s = if samples.is_empty() {
            0.0
        } else {
            let pos = px as f32 / (pw.max(2) - 1) as f32 * (samples.len() - 1) as f32;
            let i = pos.floor() as usize;
            let frac = pos - i as f32;
            let a = samples[i] as f32;
            let b = samples[(i + 1).min(samples.len() - 1)] as f32;
            (a + (b - a) * frac) / 127.0
        };
        let y = (mid - s * gain * mid).clamp(0.0, ph as f32 - 1.0);
        // яркость — по удалённости от центра
        let level = 1.0 - ((y - mid).abs() / mid).min(1.0);
        match prev {
            Some((x0, y0)) => canvas.line(x0, y0, px as f32, y, level),
            None => canvas.put(px as i32, y as i32, level),
        }
        prev = Some((px as f32, y));
    }
    let axis_y = area.y + area.height / 2;
    for cx in (0..area.width).step_by(2) {
        set(buf, area.x + cx, axis_y, "·", Style::new().fg(th.faint()));
    }
    let bright = mix(th.accent, Rgb(255, 255, 255), 0.35);
    canvas.render(buf, area, |l| th.c(mix(th.accent, bright, l)));
}

// ---------- водопад ----------

fn heat(th: &Theme, v: f32) -> Rgb {
    let stops = [
        (0.0, Rgb(10, 10, 14)),
        (0.3, mix(th.accent, Rgb(10, 10, 14), 0.6)),
        (0.6, th.accent),
        (0.85, mix(th.accent, Rgb(255, 255, 255), 0.55)),
        (1.0, Rgb(255, 252, 240)),
    ];
    let v = v.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        let (a, ca) = w[0];
        let (b, cb) = w[1];
        if v <= b {
            return mix(ca, cb, (v - a) / (b - a));
        }
    }
    stops[stops.len() - 1].1
}

fn draw_waterfall(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    let Some(viz) = app.viz.as_ref() else { return };
    let w = area.width as usize;
    for cy in 0..area.height {
        let top = viz.history.get(cy as usize * 2);
        let bot = viz.history.get(cy as usize * 2 + 1);
        for cx in 0..w {
            let tv = top.map_or(0.0, |f| band_at(f, cx, w));
            let bv = bot.map_or(0.0, |f| band_at(f, cx, w));
            let style = Style::new().fg(th.c(heat(&th, tv))).bg(th.c(heat(&th, bv)));
            set(buf, area.x + cx as u16, area.y + cy, "▀", style);
        }
    }
}

// ---------- обложка ----------

/// Размер большой обложки для холста: квадрат по высоте с запасом снизу.
fn cover_size(area: Rect, reserve: u16) -> (u16, u16) {
    let rows = area
        .height
        .saturating_sub(reserve)
        .min(area.width / 2)
        .max(2);
    (rows * 2, rows)
}

fn centered(buf: &mut Buffer, area: Rect, y: u16, text: String, style: Style) {
    if y >= area.bottom() {
        return;
    }
    let s = trunc(&text, (area.width as usize).saturating_sub(4));
    let x = area.x + (area.width.saturating_sub(s.width() as u16)) / 2;
    Line::from(Span::styled(s, style)).render(Rect::new(x, y, area.width, 1), buf);
}

fn draw_cover_mode(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    let Some(t) = app.st.track.clone() else {
        app.layout.big_cover = None;
        centered(
            buf,
            area,
            area.y + area.height / 2,
            "Ничего не играет".into(),
            Style::new().fg(th.dim()),
        );
        return;
    };
    let (cols, rows) = cover_size(area, 6);
    app.layout.big_cover = Some((cols, rows));
    let x = area.x + area.width.saturating_sub(cols) / 2;
    let cover_rect = Rect::new(x, area.y, cols, rows);
    let url = t.cover.clone().or(t.cover_small.clone());
    match url.as_deref().and_then(|u| app.covers.get(u, cols, rows)) {
        Some(Some(c)) => c.render(cover_rect, buf, &th),
        _ => {
            for yy in 0..rows {
                for xx in 0..cols {
                    set(buf, x + xx, area.y + yy, "░", Style::new().fg(th.faint()));
                }
            }
        }
    }

    let mut y = area.y + rows + 1;
    centered(
        buf,
        area,
        y,
        t.name.clone(),
        Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
    );
    y += 1;
    let sub = if t.album.is_empty() {
        t.artists_joined()
    } else {
        format!("{} · {}", t.artists_joined(), t.album)
    };
    centered(buf, area, y, sub, Style::new().fg(th.dim()));
    y += 2;
    if let LyricsState::Ready(_, Some(l)) = &app.lyrics {
        let pos = app.st.position_now() + 250;
        if let Some(cur) = l.synced.iter().rposition(|x| x.ms <= pos) {
            let text = if l.synced[cur].text.is_empty() {
                "♪".to_string()
            } else {
                l.synced[cur].text.clone()
            };
            centered(
                buf,
                area,
                y,
                text,
                Style::new().add_modifier(Modifier::BOLD),
            );
        }
    }
    if y + 1 < area.bottom() {
        let sw = cols as usize;
        for i in 0..sw {
            let v = band_at(&app.spectrum, i, sw);
            const E: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
            let lvl = (v * 8.0).round() as usize;
            if lvl > 0 {
                set(
                    buf,
                    x + i as u16,
                    area.bottom() - 1,
                    E[lvl.min(8)],
                    Style::new().fg(th.accent_soft()),
                );
            }
        }
    }
}

// ---------- звёзды ----------

fn draw_stars(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(viz) = app.viz.as_mut() else { return };
    let dt = viz.step();
    let target_n = (area.width as usize * area.height as usize / 4).clamp(160, 900);
    while viz.stars.len() < target_n {
        let s = Star {
            x: viz.rng.next() * 2.0 - 1.0,
            y: viz.rng.next() * 2.0 - 1.0,
            z: viz.rng.next().max(0.05),
        };
        viz.stars.push(s);
    }
    viz.stars.truncate(target_n);

    // скорость: спокойный полёт + бас + рывок на ударе
    let speed = 0.2 + viz.bass * 1.1 + viz.kick * 1.6;
    let (pw, ph) = (area.width as f32 * 2.0, area.height as f32 * 4.0);
    let (cx, cy) = (pw / 2.0, ph / 2.0);
    let scale = pw.max(ph) * 0.45;
    let mut canvas = Braille::new(area);
    for i in 0..viz.stars.len() {
        let mut s = viz.stars[i];
        let pz = s.z;
        s.z -= speed * dt;
        if s.z <= 0.03 {
            s = Star {
                x: viz.rng.next() * 2.0 - 1.0,
                y: viz.rng.next() * 2.0 - 1.0,
                z: 1.0,
            };
            viz.stars[i] = s;
            continue;
        }
        viz.stars[i] = s;
        let (x1, y1) = (cx + s.x / s.z * scale, cy + s.y / s.z * scale);
        let (x0, y0) = (cx + s.x / pz * scale, cy + s.y / pz * scale);
        let level = (1.0 - s.z).powf(1.2);
        canvas.line(x0, y0, x1, y1, level);
        if s.z < 0.35 {
            // близкие звёзды — толще
            canvas.put(x1 as i32 + 1, y1 as i32, level);
            canvas.put(x1 as i32, y1 as i32 + 1, level);
        }
    }
    let kick = viz.kick;
    let far = mix(th.accent, Rgb(70, 70, 82), 0.4);
    canvas.render(buf, area, |l| {
        let near = mix(
            mix(th.accent, Rgb(255, 255, 255), 0.6),
            Rgb(255, 255, 255),
            kick * 0.5,
        );
        th.c(mix(far, near, l))
    });
}

// ---------- частицы ----------

fn draw_particles(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    let Some(t) = app.st.track.clone() else {
        app.layout.big_cover = None;
        centered(
            buf,
            area,
            area.y + area.height / 2,
            "Ничего не играет".into(),
            Style::new().fg(th.dim()),
        );
        return;
    };
    let (cols, rows) = cover_size(area, 4);
    let (cols, rows) = (cols * 3 / 4, rows * 3 / 4);
    app.layout.big_cover = Some((cols, rows));
    let url = t.cover.clone().or(t.cover_small.clone());
    let Some(Some(cover)) = url.as_deref().and_then(|u| app.covers.get(u, cols, rows)) else {
        centered(
            buf,
            area,
            area.y + area.height / 2,
            "загружаю обложку…".into(),
            Style::new().fg(th.faint()),
        );
        return;
    };
    let Some(viz) = app.viz.as_mut() else { return };
    viz.step();
    let target = viz.bass * 0.22 + viz.kick * 0.55;
    viz.explode += (target - viz.explode) * if target > viz.explode { 0.6 } else { 0.12 };
    let explode = viz.explode;
    let time = viz.started.elapsed().as_secs_f32();

    // холст из полублоков: 1 пиксель по ширине ячейки, 2 по высоте — пиксели квадратные
    let (pw, ph) = (area.width as usize, area.height as usize * 2);
    let mut px: Vec<Option<Rgb>> = vec![None; pw * ph];
    let (ox, oy) = (
        (pw as f32 - cols as f32) / 2.0,
        (ph as f32 - rows as f32 * 2.0) / 2.0,
    );
    let (ccx, ccy) = (pw as f32 / 2.0, ph as f32 / 2.0);
    let radius = (cols as f32).max(rows as f32 * 2.0) / 2.0;
    for j in 0..rows * 2 {
        for i in 0..cols {
            let hx = ox + i as f32;
            let hy = oy + j as f32;
            let (dx, dy) = (hx - ccx, hy - ccy);
            let dist = (dx * dx + dy * dy).sqrt().max(0.5);
            let (ux, uy) = (dx / dist, dy / dist);
            let h = hash01(i as u32, j as u32);
            let reach = explode * (2.0 + 16.0 * (dist / radius).powf(1.8)) * (0.6 + 0.8 * h);
            let swirl = explode * 3.0 * (time * 2.3 + h * 6.28).sin();
            let x = hx + ux * reach - uy * swirl;
            let y = hy + uy * reach + ux * swirl;
            let (xi, yi) = (x.round() as i32, y.round() as i32);
            if xi < 0 || yi < 0 || xi as usize >= pw || yi as usize >= ph {
                continue;
            }
            let c = cover.pixel(i, j);
            let c = mix(c, Rgb(255, 255, 255), viz.kick * 0.25);
            px[yi as usize * pw + xi as usize] = Some(c);
        }
    }
    for cy in 0..area.height as usize {
        for cx in 0..pw {
            let top = px[(cy * 2) * pw + cx];
            let bot = px[(cy * 2 + 1) * pw + cx];
            let (x, y) = (area.x + cx as u16, area.y + cy as u16);
            match (top, bot) {
                (Some(t), Some(b)) => set(buf, x, y, "▀", Style::new().fg(th.c(t)).bg(th.c(b))),
                (Some(t), None) => set(buf, x, y, "▀", Style::new().fg(th.c(t))),
                (None, Some(b)) => set(buf, x, y, "▄", Style::new().fg(th.c(b))),
                (None, None) => {}
            }
        }
    }
}

// ---------- караоке ----------

/// Сколько примерно поётся строка: до следующей строки, но не дольше, чем нужно на её слова.
fn sung_until(lines: &[LyricLine], cur: usize) -> u32 {
    let start = lines[cur].ms;
    let next = lines.get(cur + 1).map_or(start + 8000, |l| l.ms);
    let chars = lines[cur].text.chars().count() as u32;
    next.min(start + (chars * 230).clamp(2000, 8000))
}

/// Проигрыш: `(от, до)` — когда показывать точки вместо строки.
/// В LRCLIB паузы обычно отмечены пустой строкой; иначе — долгая тишина после строки.
fn gap_at(lines: &[LyricLine], cur: Option<usize>, pos: u32) -> Option<(u32, u32)> {
    let next_text = |from: usize| {
        lines
            .iter()
            .skip(from)
            .find(|l| !l.text.trim().is_empty())
            .map(|l| l.ms)
    };
    match cur {
        None => lines.first().map(|f| (0, f.ms)),
        Some(c) if lines[c].text.trim().is_empty() => next_text(c + 1).map(|to| (lines[c].ms, to)),
        Some(c) => {
            let until = sung_until(lines, c);
            let next = lines.get(c + 1)?.ms;
            (pos > until + 3000 && next.saturating_sub(pos) > 3000).then_some((until, next))
        }
    }
}

fn draw_karaoke(buf: &mut Buffer, area: Rect, app: &mut App) {
    let th = app.theme;
    // сколько голоса слышно — в правом верхнем углу
    let level = app.voice_level();
    let (label, style) = match level {
        100 => (
            "голос как в записи · v — убрать".to_string(),
            Style::new().fg(th.faint()),
        ),
        0 => (
            "голос убран · ↑↓ · v — вернуть".to_string(),
            Style::new().fg(th.accent()),
        ),
        l => (format!("голос {l}% · ↑↓ · v"), Style::new().fg(th.accent())),
    };
    let lw = label.width() as u16;
    if area.width > lw + 4 {
        Line::from(Span::styled(label, style))
            .render(Rect::new(area.right() - lw - 2, area.y, lw, 1), buf);
    }
    if let Some(v) = app.viz.as_mut() {
        v.step();
    }
    let mid = area.y + area.height / 2;
    let lines = match &app.lyrics {
        LyricsState::Off | LyricsState::Loading(_) => {
            centered(
                buf,
                area,
                mid,
                "ищу текст…".into(),
                Style::new().fg(th.dim()),
            );
            return;
        }
        LyricsState::Ready(_, None) => {
            let title = app
                .st
                .track
                .as_ref()
                .map(|t| t.name.clone())
                .unwrap_or_default();
            centered(
                buf,
                area,
                mid - 1,
                title,
                Style::new().fg(th.accent()).add_modifier(Modifier::BOLD),
            );
            centered(
                buf,
                area,
                mid + 1,
                "текст не найден".into(),
                Style::new().fg(th.faint()),
            );
            return;
        }
        LyricsState::Ready(_, Some(l)) if l.synced.is_empty() => {
            let plain: Vec<String> = l
                .plain
                .as_deref()
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect();
            let top = area.y + 1;
            centered(
                buf,
                area,
                top,
                "текст без синхронизации".into(),
                Style::new().fg(th.faint()),
            );
            for (i, s) in plain
                .iter()
                .take(area.height.saturating_sub(3) as usize)
                .enumerate()
            {
                centered(
                    buf,
                    area,
                    top + 2 + i as u16,
                    s.clone(),
                    Style::new().fg(th.dim()),
                );
            }
            return;
        }
        LyricsState::Ready(_, Some(l)) => l.synced.clone(),
    };

    if app.bigfont.is_none() {
        app.bigfont = Some(BigFont::load());
    }
    let font = app.bigfont.as_ref().and_then(|f| f.as_ref());
    let pos = app.st.position_now() + 150;
    let cur = lines.iter().rposition(|x| x.ms <= pos);
    let next_i = cur.map_or(0, |c| c + 1);

    let gap = gap_at(&lines, cur, pos);

    let text_of = |i: usize| -> String {
        lines
            .get(i)
            .map(|l| {
                if l.text.is_empty() {
                    "♪".to_string()
                } else {
                    l.text.clone()
                }
            })
            .unwrap_or_default()
    };
    let small = |buf: &mut Buffer, y: u16, i: usize, style: Style| {
        if y >= area.y && y < area.bottom() {
            centered(buf, area, y, text_of(i), style);
        }
    };

    if let Some((from, to)) = gap {
        // три точки, загорающиеся к началу следующей строки
        let q = ((pos.saturating_sub(from)) as f32 / (to.saturating_sub(from)).max(1) as f32)
            .clamp(0.0, 1.0);
        let lit = (q * 3.0).ceil() as usize;
        let mut spans = vec![];
        for d in 0..3 {
            let style = if d < lit {
                Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(th.faint())
            };
            spans.push(Span::styled("●", style));
            if d < 2 {
                spans.push(Span::raw("   "));
            }
        }
        let w = 9u16;
        Line::from(spans).render(
            Rect::new(area.x + area.width.saturating_sub(w) / 2, mid, w, 1),
            buf,
        );
        if let Some(c) = cur {
            small(buf, mid.saturating_sub(3), c, Style::new().fg(th.faint()));
        }
        small(buf, mid + 3, next_i, Style::new().fg(th.dim()));
        small(buf, mid + 5, next_i + 1, Style::new().fg(th.faint()));
        return;
    }

    let c = cur.unwrap_or(0);
    let text = text_of(c);
    let until = sung_until(&lines, c);
    let start = lines[c].ms;
    let progress = ((pos.saturating_sub(start)) as f32
        / (until.saturating_sub(start)).max(1) as f32)
        .clamp(0.0, 1.0);
    let sung = th.c(mix(th.accent, Rgb(255, 255, 255), 0.25));
    let ahead = th.c(Rgb(120, 120, 128));

    // крупно: подбираем размер, чтобы влезло в 2–3 строки
    let max_w = (area.width as f32 * 2.0 - 8.0).max(20.0);
    let mut big: Option<(f32, Vec<String>)> = None;
    if let Some(font) = font {
        for px in [22.0f32, 18.0, 14.0, 11.0] {
            let rows_per = (px / 2.0).ceil() as u16;
            let wrapped = font.wrap(&text, px, max_w);
            let total_h = wrapped.len() as u16 * (rows_per + 1);
            if wrapped.len() <= 3
                && total_h + 8 <= area.height
                && wrapped.iter().all(|l| font.measure(l, px) <= max_w)
            {
                big = Some((px, wrapped));
                break;
            }
        }
    }

    let (block_top, block_h) = match (&big, font) {
        (Some((px, wrapped)), Some(font)) => {
            let rows_per = (px / 2.0).ceil() as u16;
            let block_h = wrapped.len() as u16 * (rows_per + 1);
            let top = mid.saturating_sub(block_h / 2);
            let widths: Vec<f32> = wrapped.iter().map(|l| font.measure(l, *px)).collect();
            let total: f32 = widths.iter().sum();
            let wipe = progress * total;
            let mut done = 0.0f32;
            for (k, line) in wrapped.iter().enumerate() {
                let bm = font.rasterize(line, *px);
                let x = area.x + area.width.saturating_sub(bigtext::cells_w(&bm)) / 2;
                let y = top + k as u16 * (rows_per + 1);
                let offset = done;
                bigtext::draw(buf, area, x, y, &bm, |p| {
                    if offset + (p as f32) < wipe {
                        sung
                    } else {
                        ahead
                    }
                });
                done += widths[k];
            }
            (top, block_h)
        }
        _ => {
            // без шрифта — обычный жирный текст с заливкой по символам
            let chars: Vec<char> = text.chars().collect();
            let n_sung = (progress * chars.len() as f32).round() as usize;
            let a: String = chars[..n_sung].iter().collect();
            let b: String = chars[n_sung..].iter().collect();
            let w = (a.width() + b.width()) as u16;
            let x = area.x + area.width.saturating_sub(w) / 2;
            Line::from(vec![
                Span::styled(a, Style::new().fg(sung).add_modifier(Modifier::BOLD)),
                Span::styled(b, Style::new().fg(ahead).add_modifier(Modifier::BOLD)),
            ])
            .render(Rect::new(x, mid, w.min(area.width), 1), buf);
            (mid, 1)
        }
    };

    // соседние строки обычным текстом
    if c >= 1 {
        small(
            buf,
            block_top.saturating_sub(2),
            c - 1,
            Style::new().fg(th.faint()),
        );
    }
    if c >= 2 {
        small(
            buf,
            block_top.saturating_sub(4),
            c - 2,
            Style::new().fg(th.c(Rgb(70, 70, 76))),
        );
    }
    small(
        buf,
        block_top + block_h + 1,
        c + 1,
        Style::new().fg(th.dim()),
    );
    small(
        buf,
        block_top + block_h + 3,
        c + 2,
        Style::new().fg(th.faint()),
    );
}

// ---------- подпись снизу ----------

/// Подпись снизу; возвращает геометрию полосы прогресса для мыши.
fn draw_overlay(buf: &mut Buffer, area: Rect, app: &App, mode: VizMode) -> Option<(u16, u16, u16)> {
    let th = &app.theme;
    if area.height < 2 {
        return None;
    }
    let mut geom = None;
    let st = &app.st;
    let w = area.width as usize;
    if let Some(t) = &st.track {
        let pos = app.display_pos();
        let dur = t.duration_ms.max(1);
        let left = format!(
            "  {} {} ",
            if st.playing { "▶" } else { "❚❚" },
            fmt_time(pos)
        );
        let right = format!(" {}  ", fmt_time(dur));
        let left_w = left.width();
        let bar_w = w.saturating_sub(left_w + right.width());
        let filled =
            (((pos as f64 / dur as f64) * bar_w as f64) as usize).min(bar_w.saturating_sub(1));
        Line::from(vec![
            Span::styled(left, Style::new().fg(th.dim())),
            Span::styled("━".repeat(filled), Style::new().fg(th.accent())),
            Span::styled("●", Style::new().fg(th.accent_hi())),
            Span::styled(
                "─".repeat(bar_w.saturating_sub(filled + 1)),
                Style::new().fg(th.faint()),
            ),
            Span::styled(right, Style::new().fg(th.dim())),
        ])
        .render(Rect { height: 1, ..area }, buf);
        if bar_w > 1 {
            geom = Some((area.x + left_w as u16, area.y, bar_w as u16));
        }
    }
    // на узком экране — только номера режимов
    let compact = w < 120;
    let modes: Vec<Span> = MODES
        .iter()
        .enumerate()
        .flat_map(|(i, m)| {
            let style = if *m == mode {
                Style::new().fg(th.accent()).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(th.faint())
            };
            let label = if compact && *m != mode {
                format!("{}", i + 1)
            } else {
                format!("{} {}", i + 1, m.title())
            };
            [Span::styled(label, style), Span::raw(" ")]
        })
        .collect();
    let hint = Span::styled(" tab · esc  ", Style::new().fg(th.faint()));
    let right_w: usize = modes.iter().map(|s| s.width()).sum::<usize>() + hint.width();
    let title = st
        .track
        .as_ref()
        .map(|t| format!("  ♪ {} — {}", t.name, t.artists_joined()))
        .unwrap_or_default();
    let title = trunc(&title, w.saturating_sub(right_w + 2));
    let pad = w.saturating_sub(title.width() + right_w);
    let mut spans = vec![
        Span::styled(title, Style::new().fg(th.dim())),
        Span::raw(" ".repeat(pad)),
    ];
    spans.extend(modes);
    spans.push(hint);
    Line::from(spans).render(
        Rect {
            y: area.y + 1,
            height: 1,
            ..area
        },
        buf,
    );
    geom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_starts_at_rising_zero_crossing() {
        let wave: Vec<i8> = (0..512)
            .map(|i| ((i as f32 * 0.2 + 1.0).sin() * 100.0) as i8)
            .collect();
        let w = triggered(&wave, 256);
        assert_eq!(w.len(), 256);
        assert!(w[0] >= 0 && w[1] >= w[0], "{:?}", &w[..3]);
    }

    #[test]
    fn modes_cycle() {
        assert_eq!(VizMode::Karaoke.next(), VizMode::Bars);
        assert_eq!(VizMode::Bars.prev(), VizMode::Karaoke);
    }

    #[test]
    fn kick_detection() {
        let mut v = Viz::new(VizMode::Bars);
        for _ in 0..30 {
            v.on_spectrum(&[60u8; 48]);
        }
        assert!(v.kick < 0.5);
        let mut loud = vec![60u8; 48];
        loud[..6].fill(230);
        v.on_spectrum(&loud);
        assert!(v.kick > 0.9);
    }

    #[test]
    fn sung_duration_is_bounded() {
        let lines = vec![
            LyricLine {
                ms: 1000,
                text: "short".into(),
            },
            LyricLine {
                ms: 30_000,
                text: "next".into(),
            },
        ];
        assert_eq!(sung_until(&lines, 0), 3000);
        // долгая тишина после строки — проигрыш, пустая строка — тоже
        assert!(gap_at(&lines, Some(0), 10_000).is_some());
        assert!(gap_at(&lines, Some(0), 2_000).is_none());
        let with_break = vec![
            LyricLine {
                ms: 0,
                text: "a".into(),
            },
            LyricLine {
                ms: 5_000,
                text: "".into(),
            },
            LyricLine {
                ms: 20_000,
                text: "b".into(),
            },
        ];
        assert_eq!(gap_at(&with_break, Some(1), 6_000), Some((5_000, 20_000)));
    }
}
