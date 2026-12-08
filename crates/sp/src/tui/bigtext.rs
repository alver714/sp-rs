//! Крупный текст: строка растеризуется системным шрифтом и рисуется квадрантами
//! (▘▝▖▗▀▄▌▐█): каждая ячейка терминала — 2×2 сплошных пикселя.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

const CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Supplemental/Arial Narrow Bold.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/System/Library/Fonts/Supplemental/Verdana Bold.ttf",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
];

pub struct BigFont {
    font: FontVec,
}

/// Растр одной строки: покрытие 0..=255.
pub struct Bitmap {
    pub w: usize,
    pub h: usize,
    data: Vec<u8>,
}

impl Bitmap {
    pub fn on(&self, x: usize, y: usize) -> bool {
        x < self.w && y < self.h && self.data[y * self.w + x] >= 110
    }
}

impl BigFont {
    pub fn load() -> Option<Self> {
        if let Ok(p) = std::env::var("SP_FONT") {
            if let Some(f) = std::fs::read(p)
                .ok()
                .and_then(|b| FontVec::try_from_vec(b).ok())
            {
                return Some(Self { font: f });
            }
        }
        CANDIDATES.iter().find_map(|p| {
            let bytes = std::fs::read(p).ok()?;
            FontVec::try_from_vec(bytes).ok().map(|font| Self { font })
        })
    }

    /// Ширина строки в пикселях при высоте `px`.
    pub fn measure(&self, text: &str, px: f32) -> f32 {
        let sf = self.font.as_scaled(PxScale::from(px));
        let mut w = 0.0;
        let mut prev = None;
        for c in text.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                w += sf.kern(p, id);
            }
            w += sf.h_advance(id);
            prev = Some(id);
        }
        w
    }

    pub fn rasterize(&self, text: &str, px: f32) -> Bitmap {
        let sf = self.font.as_scaled(PxScale::from(px));
        let w = self.measure(text, px).ceil() as usize + 2;
        let h = px.ceil() as usize;
        let mut data = vec![0u8; w * h];
        let mut x = 1.0f32;
        let mut prev = None;
        for c in text.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(px), point(x, sf.ascent()));
            x += sf.h_advance(id);
            prev = Some(id);
            let Some(og) = self.font.outline_glyph(glyph) else {
                continue;
            };
            let b = og.px_bounds();
            og.draw(|gx, gy, cov| {
                let px_ = b.min.x as i32 + gx as i32;
                let py_ = b.min.y as i32 + gy as i32;
                if px_ >= 0 && py_ >= 0 && (px_ as usize) < w && (py_ as usize) < h {
                    let i = py_ as usize * w + px_ as usize;
                    data[i] = data[i].max((cov * 255.0) as u8);
                }
            });
        }
        Bitmap { w, h, data }
    }

    /// Переносит текст по словам так, чтобы каждая строка была не шире `max_w` пикселей.
    pub fn wrap(&self, text: &str, px: f32, max_w: f32) -> Vec<String> {
        let mut lines: Vec<String> = vec![];
        let mut cur = String::new();
        for word in text.split_whitespace() {
            let candidate = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if self.measure(&candidate, px) <= max_w || cur.is_empty() {
                cur = candidate;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur = word.to_string();
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }
}

const QUADS: [&str; 16] = [
    " ", "▘", "▝", "▀", "▖", "▌", "▞", "▛", "▗", "▚", "▐", "▜", "▄", "▙", "▟", "█",
];

/// Ширина растра в ячейках.
pub fn cells_w(bm: &Bitmap) -> u16 {
    bm.w.div_ceil(2) as u16
}

pub fn cells_h(bm: &Bitmap) -> u16 {
    bm.h.div_ceil(2) as u16
}

/// Рисует растр с верхним левым углом в `(x, y)`. Цвет ячейки выбирает `color(px_x)`.
pub fn draw(
    buf: &mut Buffer,
    clip: Rect,
    x: u16,
    y: u16,
    bm: &Bitmap,
    color: impl Fn(usize) -> Color,
) {
    for cy in 0..cells_h(bm) {
        for cx in 0..cells_w(bm) {
            let (px, py) = (cx as usize * 2, cy as usize * 2);
            let bits = bm.on(px, py) as usize
                | (bm.on(px + 1, py) as usize) << 1
                | (bm.on(px, py + 1) as usize) << 2
                | (bm.on(px + 1, py + 1) as usize) << 3;
            if bits == 0 {
                continue;
            }
            let (tx, ty) = (x + cx, y + cy);
            if tx < clip.x || ty < clip.y || tx >= clip.right() || ty >= clip.bottom() {
                continue;
            }
            if let Some(c) = buf.cell_mut((tx, ty)) {
                c.set_symbol(QUADS[bits])
                    .set_style(Style::new().fg(color(px)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_cyrillic_and_wraps() {
        let Some(f) = BigFont::load() else {
            eprintln!("нет системного шрифта — пропускаю");
            return;
        };
        let bm = f.rasterize("Привет", 16.0);
        assert!(bm.w > 30 && bm.h == 16);
        assert!(
            (0..bm.h).any(|y| (0..bm.w).any(|x| bm.on(x, y))),
            "пустой растр"
        );
        let lines = f.wrap("любовь это глагол любовь это действие", 16.0, 120.0);
        assert!(lines.len() >= 2);
        assert!(
            lines
                .iter()
                .all(|l| f.measure(l, 16.0) <= 120.0 || !l.contains(' '))
        );
    }
}
