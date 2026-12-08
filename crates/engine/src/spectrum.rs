//! Визуализатор: перехватываем PCM на пути в аудиовыход и считаем спектр.
//!
//! rodio держит в очереди ~26 пакетов (около секунды), поэтому каждому пакету
//! приписываем момент, когда он реально зазвучит, и анализируем то, что звучит сейчас.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librespot_playback::audio_backend::{Sink, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

const RATE: f32 = 44_100.0;
pub const FFT_SIZE: usize = 2048;
pub const BANDS: usize = 48;

#[derive(Default)]
pub struct Tap {
    inner: Mutex<TapInner>,
}

struct TapInner {
    packets: VecDeque<(Instant, Vec<f32>)>,
    next_play_at: Instant,
}

impl Default for TapInner {
    fn default() -> Self {
        Self {
            packets: VecDeque::new(),
            next_play_at: Instant::now(),
        }
    }
}

impl Tap {
    fn push(&self, interleaved: &[f64]) {
        let mono: Vec<f32> = interleaved
            .chunks_exact(2)
            .map(|lr| ((lr[0] + lr[1]) * 0.5) as f32)
            .collect();
        if mono.is_empty() {
            return;
        }
        let dur = Duration::from_secs_f32(mono.len() as f32 / RATE);
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap();
        let play_at = g.next_play_at.max(now);
        g.next_play_at = play_at + dur;
        g.packets.push_back((play_at, mono));
        // держим не больше ~3 секунд
        let horizon = now.checked_sub(Duration::from_millis(300)).unwrap_or(now);
        while g.packets.len() > 2
            && g.packets
                .front()
                .is_some_and(|(t, s)| *t + Duration::from_secs_f32(s.len() as f32 / RATE) < horizon)
        {
            g.packets.pop_front();
        }
    }

    fn reset(&self) {
        let mut g = self.inner.lock().unwrap();
        g.packets.clear();
        g.next_play_at = Instant::now();
    }

    /// Последние `n` сэмплов, которые уже звучат. `None`, если звука нет.
    pub fn window(&self, n: usize) -> Option<Vec<f32>> {
        let now = Instant::now();
        let g = self.inner.lock().unwrap();
        let mut chunks: Vec<&[f32]> = Vec::new();
        let mut total = 0;
        let mut newest = true;
        for (play_at, samples) in g.packets.iter().rev() {
            if *play_at > now {
                continue;
            }
            if newest {
                newest = false;
                // самый свежий начавшийся пакет давно доиграл — звук кончился
                let end = *play_at + Duration::from_secs_f32(samples.len() as f32 / RATE);
                if end + Duration::from_millis(150) < now {
                    return None;
                }
            }
            let played = (((now - *play_at).as_secs_f32() * RATE) as usize).min(samples.len());
            chunks.push(&samples[..played]);
            total += played;
            if total >= n {
                break;
            }
        }
        if total < n / 2 {
            return None;
        }
        let mut out: Vec<f32> = Vec::with_capacity(total.max(n));
        for c in chunks.iter().rev() {
            out.extend_from_slice(c);
        }
        if out.len() > n {
            out.drain(..out.len() - n);
        } else {
            let pad = n - out.len();
            out.splice(0..0, std::iter::repeat_n(0.0, pad));
        }
        Some(out)
    }
}

/// Обёртка над настоящим аудиовыходом.
/// Эквалайзер → перехват для визуализатора → настоящий выход.
pub struct TapSink {
    pub inner: Box<dyn Sink>,
    pub tap: Arc<Tap>,
    pub eq: Arc<Mutex<crate::eq::Equalizer>>,
    /// Своё на каждый плеер: у фильтра есть история сэмплов.
    pub vocal: crate::vocal::VocalRemover,
    /// Сколько голоса убрать, 0..=100 — общее для всех плееров.
    pub vocal_cut: Arc<std::sync::atomic::AtomicU8>,
}

impl Sink for TapSink {
    fn start(&mut self) -> SinkResult<()> {
        self.tap.reset();
        self.vocal.reset();
        self.inner.start()
    }

    fn stop(&mut self) -> SinkResult<()> {
        let r = self.inner.stop();
        self.tap.reset();
        self.vocal.reset();
        r
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        match packet {
            AudioPacket::Samples(mut s) => {
                let cut = self.vocal_cut.load(std::sync::atomic::Ordering::Relaxed);
                self.vocal.set_cut(cut as f64 / 100.0);
                self.vocal.process(&mut s);
                if let Ok(mut eq) = self.eq.lock() {
                    eq.process(&mut s);
                }
                self.tap.push(&s);
                self.inner.write(AudioPacket::Samples(s), converter)
            }
            raw => self.inner.write(raw, converter),
        }
    }
}

pub struct Analyzer {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex32>,
    smooth: [f32; BANDS],
    peak_db: f32,
    /// Диапазоны бинов FFT для каждой полосы.
    ranges: Vec<(usize, usize, f32)>,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|i| {
                0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32).cos()
            })
            .collect();
        let bin_hz = RATE / FFT_SIZE as f32;
        let (lo, hi) = (40.0f32, 16_000.0f32);
        let ranges = (0..BANDS)
            .map(|b| {
                let f0 = lo * (hi / lo).powf(b as f32 / BANDS as f32);
                let f1 = lo * (hi / lo).powf((b + 1) as f32 / BANDS as f32);
                let k0 = ((f0 / bin_hz) as usize).max(1);
                let k1 = ((f1 / bin_hz) as usize).max(k0 + 1).min(FFT_SIZE / 2);
                let center = (f0 * f1).sqrt();
                // наклон +4.5 дБ/октава: у высоких частот меньше энергии
                let tilt = 4.5 * (center / 1000.0).log2();
                (k0, k1, tilt)
            })
            .collect();
        Self {
            fft,
            window,
            buf: vec![Complex32::default(); FFT_SIZE],
            smooth: [0.0; BANDS],
            peak_db: -30.0,
            ranges,
        }
    }

    /// Следующий кадр. `samples = None` — тишина, полосы плавно опускаются.
    /// Возвращает `None`, когда всё уже затухло.
    pub fn frame(&mut self, samples: Option<&[f32]>) -> Option<Vec<u8>> {
        let mut raw = [0.0f32; BANDS];
        if let Some(s) = samples {
            for (i, c) in self.buf.iter_mut().enumerate() {
                *c = Complex32::new(s.get(i).copied().unwrap_or(0.0) * self.window[i], 0.0);
            }
            self.fft.process(&mut self.buf);
            let mut frame_peak = f32::MIN;
            let mut dbs = [0.0f32; BANDS];
            for (b, &(k0, k1, tilt)) in self.ranges.iter().enumerate() {
                let mag = self.buf[k0..k1]
                    .iter()
                    .map(|c| c.norm())
                    .fold(0.0f32, f32::max);
                let db = 20.0 * (mag / FFT_SIZE as f32 + 1e-9).log10() + tilt;
                dbs[b] = db;
                frame_peak = frame_peak.max(db);
            }
            // автоусиление: быстро догоняем пик, медленно отпускаем
            self.peak_db = if frame_peak > self.peak_db {
                frame_peak
            } else {
                (self.peak_db - 0.15).max(frame_peak).max(-60.0)
            };
            const RANGE_DB: f32 = 42.0;
            for b in 0..BANDS {
                raw[b] = ((dbs[b] - (self.peak_db - RANGE_DB)) / RANGE_DB).clamp(0.0, 1.0);
            }
        }
        let mut alive = false;
        for b in 0..BANDS {
            let v = if raw[b] > self.smooth[b] {
                raw[b]
            } else {
                self.smooth[b] * 0.82 + raw[b] * 0.18
            };
            self.smooth[b] = if v < 0.01 { 0.0 } else { v };
            alive |= self.smooth[b] > 0.0;
        }
        if !alive && samples.is_none() {
            return None;
        }
        Some(self.smooth.iter().map(|v| (v * 255.0) as u8).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_hits_the_right_band() {
        let mut a = Analyzer::new();
        let f = 1000.0;
        let s: Vec<f32> = (0..FFT_SIZE)
            .map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / RATE).sin())
            .collect();
        let mut bands = Vec::new();
        for _ in 0..5 {
            bands = a.frame(Some(&s)).unwrap();
        }
        let (max_i, _) = bands.iter().enumerate().max_by_key(|(_, v)| **v).unwrap();
        let center = |b: usize| 40.0f32 * (400.0f32).powf((b as f32 + 0.5) / BANDS as f32);
        assert!(
            (center(max_i) / f - 1.0).abs() < 0.2,
            "band {max_i} ~ {}Hz",
            center(max_i)
        );
    }

    #[test]
    fn silence_decays_to_none() {
        let mut a = Analyzer::new();
        let s = vec![0.5f32; FFT_SIZE];
        a.frame(Some(&s));
        let mut frames = 0;
        while a.frame(None).is_some() {
            frames += 1;
            assert!(frames < 200);
        }
    }

    #[test]
    fn tap_window_tracks_playback_clock() {
        let tap = Tap::default();
        tap.push(&vec![0.25f64; 4410 * 2]); // 100 мс
        std::thread::sleep(Duration::from_millis(60));
        let w = tap.window(1024).expect("audio is playing");
        assert_eq!(w.len(), 1024);
        assert!(w.iter().any(|v| *v > 0.2));
    }
}
