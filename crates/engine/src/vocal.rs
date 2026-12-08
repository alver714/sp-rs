//! Удаление голоса для караоке: спектральное приглушение центра стереокартины.
//!
//! Голос в студийных миксах почти всегда стоит по центру — одинаков в левом и правом канале.
//! Звук режется на кадры (STFT, 2048 сэмплов, шаг 512), в каждой частоте сравниваются каналы:
//! совпадающая (центральная) часть середины M = (L+R)/2 приглушается, разностная S = (L−R)/2
//! (стереоинструменты, ревербы) не трогается. Работаем только в полосе голоса — бас, бочка
//! и тарелки остаются целыми. Задержка — один кадр (~46 мс).

use std::sync::Arc;

use rustfft::num_complex::Complex64;
use rustfft::{Fft, FftPlanner};

const N: usize = 2048;
const HOP: usize = N / 4;
const RATE: f64 = 44_100.0;

pub struct VocalRemover {
    /// Сколько голоса убрать: 0 — ничего, 1 — весь.
    cut: f64,
    active: bool,
    fft: Arc<dyn Fft<f64>>,
    ifft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    norm: f64,
    /// Вес полосы голоса для каждого бина 0..=N/2.
    band: Vec<f64>,
    /// История входа (последние N сэмплов) по каналам — кольцевой буфер.
    hist: [Vec<f64>; 2],
    /// Куда писать следующий сэмпл истории.
    pos: usize,
    /// Накопитель overlap-add по каналам.
    acc: [Vec<f64>; 2],
    /// Готовые к выдаче стереокадры.
    out: std::collections::VecDeque<[f64; 2]>,
    filled: usize,
    /// Сглаженная «центральность» по бинам (меньше «булькающих» артефактов).
    center: Vec<f64>,
    bufs: [Vec<Complex64>; 2],
}

fn smoothstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Default for VocalRemover {
    fn default() -> Self {
        Self::new()
    }
}

impl VocalRemover {
    pub fn new() -> Self {
        let mut planner = FftPlanner::new();
        // периодическое окно Ханна; анализ и синтез одним окном → Ханн² с шагом N/4
        let window: Vec<f64> = (0..N)
            .map(|n| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / N as f64).cos())
            .collect();
        let norm: f64 = (0..N / HOP).map(|k| window[(k * HOP) % N].powi(2)).sum();
        let band = (0..=N / 2)
            .map(|k| {
                let f = k as f64 * RATE / N as f64;
                smoothstep(110.0, 220.0, f) * (1.0 - smoothstep(7_000.0, 11_000.0, f))
            })
            .collect();
        let mut v = Self {
            cut: 0.0,
            active: false,
            fft: planner.plan_fft_forward(N),
            ifft: planner.plan_fft_inverse(N),
            window,
            norm,
            band,
            hist: [vec![0.0; N], vec![0.0; N]],
            pos: 0,
            acc: [vec![0.0; N], vec![0.0; N]],
            out: Default::default(),
            filled: 0,
            center: vec![0.0; N / 2 + 1],
            bufs: [vec![Complex64::default(); N], vec![Complex64::default(); N]],
        };
        v.reset();
        v
    }

    /// `cut` — доля голоса, которую убрать (0..=1).
    pub fn set_cut(&mut self, cut: f64) {
        let cut = cut.clamp(0.0, 1.0);
        let active = cut > 0.001;
        if active && !self.active {
            self.reset();
        }
        self.active = active;
        self.cut = cut;
    }

    pub fn reset(&mut self) {
        for c in 0..2 {
            self.hist[c].iter_mut().for_each(|v| *v = 0.0);
            self.acc[c].iter_mut().for_each(|v| *v = 0.0);
        }
        self.out.clear();
        // запас в один шаг, чтобы выдавать по сэмплу на каждый входной
        self.out.extend(std::iter::repeat_n([0.0, 0.0], HOP));
        self.filled = 0;
        self.pos = 0;
        self.center.iter_mut().for_each(|v| *v = 0.0);
    }

    /// Обрабатывает чередующиеся стерео-сэмплы на месте (с задержкой на кадр).
    pub fn process(&mut self, samples: &mut [f64]) {
        if !self.active {
            return;
        }
        for frame in samples.chunks_exact_mut(2) {
            self.hist[0][self.pos] = frame[0];
            self.hist[1][self.pos] = frame[1];
            self.pos = (self.pos + 1) % N;
            self.filled += 1;
            if self.filled == HOP {
                self.filled = 0;
                self.hop();
            }
            let o = self.out.pop_front().unwrap_or([0.0, 0.0]);
            frame[0] = o[0];
            frame[1] = o[1];
        }
    }

    fn hop(&mut self) {
        for c in 0..2 {
            // самый старый сэмпл лежит там, куда будем писать следующий
            for (i, b) in self.bufs[c].iter_mut().enumerate() {
                *b = Complex64::new(self.hist[c][(self.pos + i) % N] * self.window[i], 0.0);
            }
            self.fft.process(&mut self.bufs[c]);
        }
        let keep = 1.0 - self.cut;
        for k in 1..N / 2 {
            let w = self.band[k];
            if w <= 0.0 {
                continue;
            }
            let (l, r) = (self.bufs[0][k], self.bufs[1][k]);
            let (pl, pr) = (l.norm_sqr(), r.norm_sqr());
            let energy = pl + pr;
            // 1 — одинаковы по амплитуде и фазе (центр), 0 — разные или с одной стороны
            let sim = if energy > 1e-12 {
                (2.0 * (l * r.conj()).re / energy).max(0.0)
            } else {
                0.0
            };
            let c = &mut self.center[k];
            *c = if sim > *c {
                0.6 * sim + 0.4 * *c
            } else {
                0.3 * sim + 0.7 * *c
            };
            let gain_mid = 1.0 - (1.0 - keep) * w * c.powi(3);
            let mid = (l + r) * 0.5;
            let side = (l - r) * 0.5;
            let (nl, nr) = (mid * gain_mid + side, mid * gain_mid - side);
            self.bufs[0][k] = nl;
            self.bufs[1][k] = nr;
            // отрицательные частоты — сопряжённые
            self.bufs[0][N - k] = nl.conj();
            self.bufs[1][N - k] = nr.conj();
        }
        for c in 0..2 {
            self.ifft.process(&mut self.bufs[c]);
            let scale = 1.0 / (N as f64 * self.norm);
            for i in 0..N {
                self.acc[c][i] += self.bufs[c][i].re * self.window[i] * scale;
            }
        }
        // первые HOP сэмплов накопителя больше не получат вкладов — выдаём
        for i in 0..HOP {
            self.out.push_back([self.acc[0][i], self.acc[1][i]]);
        }
        for c in 0..2 {
            self.acc[c].copy_within(HOP.., 0);
            self.acc[c][N - HOP..].iter_mut().for_each(|v| *v = 0.0);
        }
    }

    pub fn latency_frames() -> usize {
        N
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(f: f64, i: usize) -> f64 {
        (2.0 * std::f64::consts::PI * f * i as f64 / RATE).sin()
    }

    /// Прогоняет `secs` секунд стерео-сигнала и возвращает RMS левого и правого канала
    /// на установившемся участке.
    fn run(cut: f64, signal: impl Fn(usize) -> (f64, f64)) -> (f64, f64) {
        let mut v = VocalRemover::new();
        v.set_cut(cut);
        let total = 44_100;
        let mut s: Vec<f64> = (0..total)
            .flat_map(|i| {
                let (l, r) = signal(i);
                [l, r]
            })
            .collect();
        // кусками разного размера, как приходят пакеты от плеера
        let mut pos = 0;
        for (i, len) in [1000usize, 4096, 333, 8192].iter().cycle().enumerate() {
            if pos >= s.len() || i > 1000 {
                break;
            }
            let end = (pos + len * 2).min(s.len());
            v.process(&mut s[pos..end]);
            pos = end;
        }
        let tail = &s[s.len() / 2..];
        let rms = |ch: usize| {
            (tail.iter().skip(ch).step_by(2).map(|x| x * x).sum::<f64>() / (tail.len() / 2) as f64)
                .sqrt()
        };
        (rms(0), rms(1))
    }

    #[test]
    fn removes_centered_voice() {
        // «голос» 1 кГц по центру
        let (l, r) = run(1.0, |i| (0.5 * sine(1000.0, i), 0.5 * sine(1000.0, i)));
        assert!(l < 0.02 && r < 0.02, "осталось {l:.3} / {r:.3}");
    }

    #[test]
    fn keeps_side_instruments_and_bass() {
        // гитара 1 кГц только слева — не центр, остаётся
        let (l, _) = run(1.0, |i| (0.5 * sine(1000.0, i), 0.0));
        assert!((l - 0.5 / 2f64.sqrt()).abs() < 0.03, "{l:.3}");
        // бас 60 Гц по центру — вне полосы голоса, остаётся
        let (l, r) = run(1.0, |i| (0.5 * sine(60.0, i), 0.5 * sine(60.0, i)));
        assert!(l > 0.33 && r > 0.33, "{l:.3} / {r:.3}");
    }

    #[test]
    fn partial_cut_and_transparency() {
        let full = 0.5 / 2f64.sqrt();
        let (l, _) = run(0.5, |i| (0.5 * sine(1000.0, i), 0.5 * sine(1000.0, i)));
        assert!(l > full * 0.4 && l < full * 0.6, "{l:.3}");
        // выключено — сэмплы не трогаются вовсе
        let mut v = VocalRemover::new();
        let mut s = vec![0.1, -0.2, 0.3, -0.4];
        v.process(&mut s);
        assert_eq!(s, vec![0.1, -0.2, 0.3, -0.4]);
    }

    #[test]
    fn processing_with_no_center_is_a_pure_delay() {
        // анти-фаза (чистая «сторона») проходит без изменений, только с задержкой
        let mut v = VocalRemover::new();
        v.set_cut(1.0);
        let total = 20_000;
        let input: Vec<f64> = (0..total)
            .map(|i| 0.4 * sine(700.0, i) + 0.2 * sine(3100.0, i))
            .collect();
        let mut s: Vec<f64> = input.iter().flat_map(|x| [*x, -*x]).collect();
        v.process(&mut s);
        // ищем задержку по корреляции
        let delay = (0..N + HOP + 8)
            .min_by(|&a, &b| {
                let err = |d: usize| {
                    (8000..12000)
                        .map(|i| (s[i * 2] - input[i - d]).powi(2))
                        .sum::<f64>()
                };
                err(a).total_cmp(&err(b))
            })
            .unwrap();
        let err: f64 = (8000..12000)
            .map(|i| (s[i * 2] - input[i - delay]).abs())
            .fold(0.0, f64::max);
        assert!(err < 1e-6, "задержка {delay}, ошибка {err}");
        assert!(delay <= VocalRemover::latency_frames() + HOP);
    }
}
