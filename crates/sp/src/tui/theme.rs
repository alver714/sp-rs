//! Цвета: truecolor, где он есть, иначе палитра из 256 цветов.

use ratatui::style::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

pub const SPOTIFY_GREEN: Rgb = Rgb(30, 215, 96);

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub truecolor: bool,
    pub accent: Rgb,
}

impl Theme {
    pub fn new() -> Self {
        Self {
            truecolor: detect_truecolor(),
            accent: SPOTIFY_GREEN,
        }
    }

    pub fn c(&self, rgb: Rgb) -> Color {
        if self.truecolor {
            Color::Rgb(rgb.0, rgb.1, rgb.2)
        } else {
            Color::Indexed(rgb_to_256(rgb))
        }
    }

    pub fn accent(&self) -> Color {
        self.c(self.accent)
    }

    /// Акцент, смешанный с серым — для второстепенного.
    pub fn accent_soft(&self) -> Color {
        self.c(mix(self.accent, Rgb(128, 128, 128), 0.45))
    }

    /// Акцент светлее — для верхушек спектра.
    pub fn accent_hi(&self) -> Color {
        self.c(mix(self.accent, Rgb(255, 255, 255), 0.35))
    }

    pub fn dim(&self) -> Color {
        self.c(Rgb(135, 135, 135))
    }

    pub fn faint(&self) -> Color {
        self.c(Rgb(95, 95, 95))
    }

    pub fn warn(&self) -> Color {
        self.c(Rgb(230, 180, 60))
    }

    pub fn error(&self) -> Color {
        self.c(Rgb(235, 90, 90))
    }
}

fn detect_truecolor() -> bool {
    if let Ok(v) = std::env::var("SP_TRUECOLOR") {
        return v == "1" || v == "true";
    }
    let colorterm = std::env::var("COLORTERM")
        .unwrap_or_default()
        .to_lowercase();
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        return true;
    }
    matches!(
        std::env::var("TERM_PROGRAM").unwrap_or_default().as_str(),
        "iTerm.app" | "WezTerm" | "ghostty" | "vscode" | "WarpTerminal"
    )
}

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb(l(a.0, b.0), l(a.1, b.1), l(a.2, b.2))
}

const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn nearest_cube(v: u8) -> usize {
    CUBE.iter()
        .enumerate()
        .min_by_key(|(_, c)| (**c as i32 - v as i32).abs())
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn dist(a: Rgb, b: Rgb) -> i32 {
    let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2);
    d(a.0, b.0) * 3 + d(a.1, b.1) * 4 + d(a.2, b.2) * 2
}

pub fn rgb_to_256(c: Rgb) -> u8 {
    let (ri, gi, bi) = (nearest_cube(c.0), nearest_cube(c.1), nearest_cube(c.2));
    let cube = Rgb(CUBE[ri], CUBE[gi], CUBE[bi]);
    let cube_idx = 16 + 36 * ri + 6 * gi + bi;
    let avg = (c.0 as u32 + c.1 as u32 + c.2 as u32) / 3;
    let gi = ((avg.saturating_sub(8)) / 10).min(23) as u8;
    let gv = 8 + gi * 10;
    let gray = Rgb(gv, gv, gv);
    if dist(c, gray) < dist(c, cube) {
        232 + gi
    } else {
        cube_idx as u8
    }
}

pub fn rgb_to_hsv(c: Rgb) -> (f32, f32, f32) {
    let (r, g, b) = (c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    ((h + 360.0) % 360.0, s, max)
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgb {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let f = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb(f(r), f(g), f(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_mapping() {
        assert_eq!(rgb_to_256(Rgb(0, 0, 0)), 16);
        assert_eq!(rgb_to_256(Rgb(255, 255, 255)), 231);
        assert_eq!(rgb_to_256(Rgb(128, 128, 128)), 244);
        assert_eq!(rgb_to_256(Rgb(255, 0, 0)), 196);
    }

    #[test]
    fn hsv_roundtrip() {
        let c = Rgb(30, 215, 96);
        let (h, s, v) = rgb_to_hsv(c);
        let back = hsv_to_rgb(h, s, v);
        assert!((back.0 as i32 - c.0 as i32).abs() <= 1);
        assert!((back.1 as i32 - c.1 as i32).abs() <= 1);
        assert!((back.2 as i32 - c.2 as i32).abs() <= 1);
    }
}
