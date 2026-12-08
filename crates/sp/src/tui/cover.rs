//! Обложка полублоками ▀ и акцентный цвет из неё.

use std::collections::HashMap;

use anyhow::Result;
use image::imageops::FilterType;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::theme::{Rgb, SPOTIFY_GREEN, Theme, hsv_to_rgb, rgb_to_hsv};

#[derive(Clone)]
pub struct Cover {
    pub cols: u16,
    pub rows: u16,
    /// cols × rows*2 пикселей
    px: Vec<Rgb>,
    pub accent: Rgb,
}

impl Cover {
    pub fn decode(bytes: &[u8], cols: u16, rows: u16) -> Result<Self> {
        let img = image::load_from_memory(bytes)?.to_rgb8();
        let small =
            image::imageops::resize(&img, cols as u32, rows as u32 * 2, FilterType::Triangle);
        let px = small.pixels().map(|p| Rgb(p[0], p[1], p[2])).collect();
        let sample = image::imageops::resize(&img, 24, 24, FilterType::Triangle);
        let accent = accent_of(sample.pixels().map(|p| Rgb(p[0], p[1], p[2])));
        Ok(Self {
            cols,
            rows,
            px,
            accent,
        })
    }

    /// Пиксель обложки: `x` в 0..cols, `y` в 0..rows*2.
    pub fn pixel(&self, x: u16, y: u16) -> Rgb {
        self.px[(y as usize).min(self.rows as usize * 2 - 1) * self.cols as usize
            + (x as usize).min(self.cols as usize - 1)]
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        for y in 0..self.rows.min(area.height) {
            for x in 0..self.cols.min(area.width) {
                let top = self.px[(2 * y as usize) * self.cols as usize + x as usize];
                let bot = self.px[(2 * y as usize + 1) * self.cols as usize + x as usize];
                if let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) {
                    cell.set_symbol("▀")
                        .set_style(Style::new().fg(theme.c(top)).bg(theme.c(bot)));
                }
            }
        }
    }
}

/// Самый «живой» цвет обложки, приведённый к читаемой яркости.
pub fn accent_of(pixels: impl Iterator<Item = Rgb>) -> Rgb {
    // гистограмма по 12 секторам оттенка, вес — насыщенность × яркость
    let mut bins = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); 12]; // вес, sum s, sum v, sum h-вектор
    let mut hx = [0.0f32; 12];
    let mut hy = [0.0f32; 12];
    for p in pixels {
        let (h, s, v) = rgb_to_hsv(p);
        if s < 0.25 || v < 0.2 {
            continue;
        }
        let w = s * v;
        let b = ((h / 30.0) as usize).min(11);
        bins[b].0 += w;
        bins[b].1 += s * w;
        bins[b].2 += v * w;
        hx[b] += h.to_radians().cos() * w;
        hy[b] += h.to_radians().sin() * w;
    }
    let (best, bin) = match bins
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))
    {
        Some((i, b)) if b.0 > 0.5 => (i, *b),
        _ => return SPOTIFY_GREEN,
    };
    let h = (hy[best].atan2(hx[best]).to_degrees() + 360.0) % 360.0;
    let s = (bin.1 / bin.0).clamp(0.55, 0.9);
    let v = (bin.2 / bin.0).clamp(0.72, 0.92);
    hsv_to_rgb(h, s, v)
}

/// Кэш обложек по (url, размер).
#[derive(Default)]
pub struct CoverCache {
    map: HashMap<(String, u16, u16), Option<Cover>>,
}

impl CoverCache {
    pub fn get(&self, url: &str, cols: u16, rows: u16) -> Option<&Option<Cover>> {
        self.map.get(&(url.to_string(), cols, rows))
    }

    pub fn mark_pending(&mut self, url: &str, cols: u16, rows: u16) {
        self.map.insert((url.to_string(), cols, rows), None);
    }

    pub fn put(&mut self, url: String, cols: u16, rows: u16, cover: Option<Cover>) {
        if self.map.len() > 64 {
            self.map.clear();
        }
        self.map.insert((url, cols, rows), cover);
    }
}

pub async fn fetch(http: &reqwest::Client, url: &str, cols: u16, rows: u16) -> Option<Cover> {
    let bytes = http.get(url).send().await.ok()?.bytes().await.ok()?;
    tokio::task::spawn_blocking(move || Cover::decode(&bytes, cols, rows).ok())
        .await
        .ok()?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_prefers_saturated() {
        let px = std::iter::repeat_n(Rgb(20, 20, 20), 400)
            .chain(std::iter::repeat_n(Rgb(200, 40, 40), 50));
        let a = accent_of(px);
        let (h, s, _) = rgb_to_hsv(a);
        assert!(!(20.0..=340.0).contains(&h), "hue {h}");
        assert!(s >= 0.55);
    }

    #[test]
    fn gray_image_falls_back() {
        assert_eq!(
            accent_of(std::iter::repeat_n(Rgb(120, 120, 120), 100)),
            SPOTIFY_GREEN
        );
    }
}
