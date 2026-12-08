//! Пятиполосный эквалайзер на биквадратных фильтрах (формулы RBJ Audio EQ Cookbook).
//! Стоит в аудиотракте перед выводом звука; при плоской АЧХ не трогает сэмплы.

use sp_proto::{EQ_BANDS_HZ, EqInfo};

const RATE: f64 = 44_100.0;
pub const BANDS: usize = 5;

pub const PRESETS: &[(&str, [f32; BANDS])] = &[
    ("flat", [0.0, 0.0, 0.0, 0.0, 0.0]),
    ("bass", [6.0, 3.0, 0.0, 0.0, 0.0]),
    ("treble", [0.0, 0.0, 0.0, 3.0, 6.0]),
    ("vocal", [-2.0, -1.0, 2.0, 4.0, 1.0]),
    ("loudness", [5.0, 1.0, -1.0, 2.0, 5.0]),
    ("rock", [4.0, 1.0, -2.0, 2.0, 4.0]),
    ("electronic", [5.0, 2.0, 0.0, 1.0, 4.0]),
    ("acoustic", [2.0, 1.0, 1.0, 2.0, 2.0]),
    ("night", [-4.0, -1.0, 1.0, 0.0, -3.0]),
];

pub const MAX_DB: f32 = 12.0;

pub fn preset(name: &str) -> Option<[f32; BANDS]> {
    PRESETS.iter().find(|(n, _)| *n == name).map(|(_, g)| *g)
}

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    LowShelf,
    Peak,
    HighShelf,
}

impl Biquad {
    fn new(kind: Kind, freq: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / RATE;
        let (sin, cos) = w0.sin_cos();
        let (b0, b1, b2, a0, a1, a2) = match kind {
            Kind::Peak => {
                let alpha = sin / (2.0 * 1.0); // Q = 1
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            Kind::LowShelf => {
                let alpha = sin / 2.0 * 2f64.sqrt(); // S = 1
                let sa = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + sa),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - sa),
                    (a + 1.0) + (a - 1.0) * cos + sa,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - sa,
                )
            }
            Kind::HighShelf => {
                let alpha = sin / 2.0 * 2f64.sqrt();
                let sa = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + sa),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - sa),
                    (a + 1.0) - (a - 1.0) * cos + sa,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - sa,
                )
            }
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// АЧХ на частоте `freq`, дБ.
    fn response_db(&self, freq: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq / RATE;
        let (z1r, z1i) = (w.cos(), -w.sin());
        let (z2r, z2i) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = self.b0 + self.b1 * z1r + self.b2 * z2r;
        let ni = self.b1 * z1i + self.b2 * z2i;
        let dr = 1.0 + self.a1 * z1r + self.a2 * z2r;
        let di = self.a1 * z1i + self.a2 * z2i;
        10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

pub struct Equalizer {
    name: String,
    gains: [f32; BANDS],
    filters: [Biquad; BANDS],
    state: [[State; BANDS]; 2],
    preamp: f64,
    active: bool,
}

impl Equalizer {
    pub fn new(name: &str, gains: &[f32]) -> Self {
        let mut eq = Self {
            name: String::new(),
            gains: [0.0; BANDS],
            filters: [Biquad::default(); BANDS],
            state: [[State::default(); BANDS]; 2],
            preamp: 1.0,
            active: false,
        };
        eq.set(name, gains);
        eq
    }

    pub fn set(&mut self, name: &str, gains: &[f32]) {
        for (i, g) in self.gains.iter_mut().enumerate() {
            *g = gains.get(i).copied().unwrap_or(0.0).clamp(-MAX_DB, MAX_DB);
        }
        self.name = name.to_string();
        for (i, f) in self.filters.iter_mut().enumerate() {
            let kind = match i {
                0 => Kind::LowShelf,
                4 => Kind::HighShelf,
                _ => Kind::Peak,
            };
            *f = Biquad::new(kind, EQ_BANDS_HZ[i] as f64, self.gains[i] as f64);
        }
        self.active = self.gains.iter().any(|g| g.abs() > 0.01);
        // запас по громкости, чтобы подъём полос не клиппил
        let boost = self.gains.iter().copied().fold(0.0f32, f32::max) as f64;
        self.preamp = 10f64.powf(-boost * 0.8 / 20.0);
    }

    pub fn info(&self) -> EqInfo {
        EqInfo {
            name: self.name.clone(),
            gains: self.gains.to_vec(),
        }
    }

    /// Обрабатывает чередующиеся стерео-сэмплы на месте.
    pub fn process(&mut self, samples: &mut [f64]) {
        if !self.active {
            return;
        }
        for frame in samples.chunks_exact_mut(2) {
            for (ch, s) in frame.iter_mut().enumerate() {
                let mut x = *s * self.preamp;
                for (b, f) in self.filters.iter().enumerate() {
                    let st = &mut self.state[ch][b];
                    let y = f.b0 * x + f.b1 * st.x1 + f.b2 * st.x2 - f.a1 * st.y1 - f.a2 * st.y2;
                    st.x2 = st.x1;
                    st.x1 = x;
                    st.y2 = st.y1;
                    st.y1 = y;
                    x = y;
                }
                *s = x.clamp(-1.0, 1.0);
            }
        }
    }

    /// Суммарная АЧХ (без предусилителя), дБ.
    pub fn response_db(&self, freq: f64) -> f64 {
        self.filters.iter().map(|f| f.response_db(freq)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_band_hits_its_gain() {
        let eq = Equalizer::new("t", &[0.0, 0.0, 6.0, 0.0, 0.0]);
        assert!(
            (eq.response_db(1000.0) - 6.0).abs() < 0.3,
            "{}",
            eq.response_db(1000.0)
        );
        assert!(eq.response_db(60.0).abs() < 0.5);
        assert!(eq.response_db(12000.0).abs() < 0.5);
    }

    #[test]
    fn shelves() {
        let eq = Equalizer::new("bass", &preset("bass").unwrap());
        assert!(eq.response_db(30.0) > 5.0, "{}", eq.response_db(30.0));
        assert!(eq.response_db(8000.0).abs() < 1.0);
        let eq = Equalizer::new("treble", &preset("treble").unwrap());
        assert!(eq.response_db(16000.0) > 5.0);
    }

    #[test]
    fn flat_is_bit_exact_and_boost_does_not_clip() {
        let mut eq = Equalizer::new("flat", &[0.0; 5]);
        let mut s = vec![0.3, -0.7, 0.99, -0.99];
        eq.process(&mut s);
        assert_eq!(s, vec![0.3, -0.7, 0.99, -0.99]);

        let mut eq = Equalizer::new("bass", &[12.0, 12.0, 0.0, 0.0, 0.0]);
        let mut s: Vec<f64> = (0..8820)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * 50.0 * i as f64 / RATE).sin() * 0.9;
                [v, v]
            })
            .collect();
        eq.process(&mut s);
        assert!(s.iter().all(|v| v.abs() <= 1.0));
    }
}
