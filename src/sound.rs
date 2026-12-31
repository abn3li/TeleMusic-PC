//! What happens to the music between the decoder and the speakers: the equalizer, the level that
//! makes songs equally loud, and a limiter so neither can clip.
use std::{
    f64::consts::PI,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

pub const BANDS: [f64; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
pub const MAX_DB: f32 = 12.0;
/// The same ready-made sounds as the phone app.
pub const PRESETS: [(&str, [f32; 10]); 5] = [
    ("Flat", [0.0; 10]),
    ("Bass", [7.0, 6.5, 5.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.5, 1.0]),
    ("Vocal", [-4.0, -3.0, -1.5, 0.0, 2.0, 4.0, 4.5, 3.5, 1.5, 0.0]),
    ("Treble", [0.0, 0.0, 0.0, -0.5, 0.0, 1.0, 2.5, 4.5, 6.0, 7.0]),
    ("Loud", [6.0, 5.0, 3.0, 0.0, -1.5, -1.0, 0.0, 2.5, 4.5, 5.5]),
];
const TARGET_LUFS: f32 = -14.0;
const STEP_FRAMES: usize = 128;
const STEP_DB: f64 = 0.5;

#[derive(Default)]
pub struct Sound {
    gains: Mutex<[f32; 10]>,
    version: AtomicU64,
}

impl Sound {
    /// All zero turns the equalizer off.
    pub fn set(&self, gains: [f32; 10]) {
        *self.gains.lock().unwrap() = gains.map(|g| g.clamp(-MAX_DB, MAX_DB));
        self.version.fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loudness {
    pub lufs: f32,
    pub peak: f32,
    pub seconds: u32,
}

impl Loudness {
    /// How far to turn the song up or down, in dB. Never up into clipping.
    pub fn level(&self) -> f32 {
        let room = -20.0 * self.peak.max(0.001).log10() - 0.5;
        (TARGET_LUFS - self.lufs).clamp(-12.0, 6.0).min(room.max(0.0))
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { b: b.map(|v| v / a[0]), a: [a[1] / a[0], a[2] / a[0]] }
    }
    fn peak(freq: f64, db: f64, rate: f64) -> Self {
        let (a, w) = (10f64.powf(db / 40.0), 2.0 * PI * freq / rate);
        let alpha = w.sin() / (2.0 * 1.41);
        Self::new(
            [1.0 + alpha * a, -2.0 * w.cos(), 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * w.cos(), 1.0 - alpha / a],
        )
    }
    fn high_pass(freq: f64, q: f64, rate: f64) -> Self {
        let w = 2.0 * PI * freq / rate;
        let (alpha, c) = (w.sin() / (2.0 * q), w.cos());
        Self::new([(1.0 + c) / 2.0, -1.0 - c, (1.0 + c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
    }
    fn high_shelf(freq: f64, db: f64, q: f64, rate: f64) -> Self {
        let (a, w) = (10f64.powf(db / 40.0), 2.0 * PI * freq / rate);
        let (alpha, c) = (w.sin() / (2.0 * q), w.cos());
        let r = 2.0 * a.sqrt() * alpha;
        Self::new(
            [
                a * ((a + 1.0) + (a - 1.0) * c + r),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                a * ((a + 1.0) + (a - 1.0) * c - r),
            ],
            [(a + 1.0) - (a - 1.0) * c + r, 2.0 * ((a - 1.0) - (a + 1.0) * c), (a + 1.0) - (a - 1.0) * c - r],
        )
    }
    fn run(&self, m: &mut [f64; 2], x: f64) -> f64 {
        let y = self.b[0] * x + m[0];
        m[0] = self.b[1] * x - self.a[0] * y + m[1];
        m[1] = self.b[2] * x - self.a[1] * y;
        y
    }
    fn db_at(&self, freq: f64, rate: f64) -> f64 {
        let w = 2.0 * PI * freq / rate;
        let size = |c: [f64; 3]| {
            let re = c[0] + c[1] * w.cos() + c[2] * (2.0 * w).cos();
            let im = c[1] * w.sin() + c[2] * (2.0 * w).sin();
            re * re + im * im
        };
        10.0 * (size(self.b) / size([1.0, self.a[0], self.a[1]])).log10()
    }
}

/// One song's way through the equalizer.
pub struct Chain {
    rate: f64,
    channels: usize,
    version: u64,
    target: [f64; 10],
    now: [f64; 10],
    filters: Vec<Biquad>,
    memory: Vec<[f64; 2]>,
    headroom: f64,
    limit: f64,
}

impl Chain {
    pub fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate: rate as f64,
            channels,
            version: u64::MAX,
            target: [0.0; 10],
            now: [0.0; 10],
            filters: vec![],
            memory: vec![[0.0; 2]; 10 * channels],
            headroom: 0.0,
            limit: 1.0,
        }
    }

    fn rebuild(&mut self) {
        self.filters = BANDS.iter().zip(self.now).map(|(f, db)| Biquad::peak(*f, db, self.rate)).collect();
        // Neighbouring bands add up, so the highest point of the whole curve comes off the level.
        let mut highest = 0f64;
        for i in 0..80 {
            let f = 20.0 * 1000f64.powf(i as f64 / 79.0);
            if f < self.rate * 0.49 {
                highest = highest.max(self.filters.iter().map(|b| b.db_at(f, self.rate)).sum());
            }
        }
        self.headroom = highest;
    }

    /// `level` is the song's own, in dB. With nothing to do the samples stay exactly as they are.
    pub fn run(&mut self, sound: &Sound, level: f32, samples: &mut [f32]) {
        let version = sound.version.load(Relaxed);
        if version != self.version
            && let Ok(gains) = sound.gains.try_lock()
        {
            let first = self.version == u64::MAX;
            self.version = version;
            // A band the song's rate can't carry is left alone.
            self.target = std::array::from_fn(|i| if BANDS[i] < self.rate * 0.45 { gains[i] as f64 } else { 0.0 });
            if first {
                self.now = self.target;
                self.rebuild();
            }
        }
        if self.now == [0.0; 10] && self.target == [0.0; 10] && level == 0.0 && self.limit > 0.9999 {
            return;
        }
        for part in samples.chunks_mut(STEP_FRAMES * self.channels) {
            if self.now != self.target {
                for (n, t) in self.now.iter_mut().zip(self.target) {
                    *n += (t - *n).clamp(-STEP_DB, STEP_DB);
                }
                self.rebuild();
            }
            let gain = 10f64.powf((level as f64 - self.headroom) / 20.0);
            for frame in part.chunks_mut(self.channels) {
                let mut peak = 0f64;
                for (c, s) in frame.iter_mut().enumerate() {
                    let mut x = *s as f64;
                    for (i, f) in self.filters.iter().enumerate() {
                        x = f.run(&mut self.memory[i * self.channels + c], x);
                    }
                    x *= gain;
                    peak = peak.max(x.abs());
                    *s = x as f32;
                }
                self.limit += (1.0 - self.limit) * 0.0002;
                if peak * self.limit > 0.99 {
                    self.limit = 0.99 / peak;
                }
                for s in frame {
                    *s = (*s as f64 * self.limit) as f32;
                }
            }
        }
    }
}

/// Measures how loud a song sounds (ITU-R BS.1770, without overlapping its windows).
pub struct Meter {
    filters: [Biquad; 2],
    memory: Vec<[[f64; 2]; 2]>,
    channels: usize,
    window: usize,
    rate: usize,
    heard: usize,
    sum: f64,
    powers: Vec<f64>,
    peak: f32,
}

impl Meter {
    pub fn new(rate: u32, channels: usize) -> Self {
        let r = rate as f64;
        Self {
            filters: [
                Biquad::high_shelf(1500.0, 4.0, std::f64::consts::FRAC_1_SQRT_2, r),
                Biquad::high_pass(38.0, 0.5, r),
            ],
            memory: vec![[[0.0; 2]; 2]; channels],
            channels,
            window: rate as usize * 2 / 5,
            rate: rate as usize,
            heard: 0,
            sum: 0.0,
            powers: vec![],
            peak: 0.0,
        }
    }

    pub fn hear(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.channels) {
            for (c, s) in frame.iter().enumerate() {
                self.peak = self.peak.max(s.abs());
                let m = &mut self.memory[c];
                let x = self.filters[0].run(&mut m[0], *s as f64);
                let y = self.filters[1].run(&mut m[1], x);
                self.sum += y * y;
            }
            self.heard += 1;
            if self.heard == self.window {
                self.powers.push(self.sum / self.window as f64);
                (self.heard, self.sum) = (0, 0.0);
            }
        }
    }

    /// None until enough was heard to tell.
    pub fn result(&self) -> Option<Loudness> {
        let seconds = (self.powers.len() * self.window / self.rate) as u32;
        let lufs = |p: f64| -0.691 + 10.0 * p.log10();
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let loud: Vec<f64> = self.powers.iter().copied().filter(|p| lufs(*p) > -70.0).collect();
        if seconds < 20 || loud.is_empty() {
            return None;
        }
        let gate = lufs(mean(&loud)) - 10.0;
        let kept: Vec<f64> = loud.into_iter().filter(|p| lufs(*p) > gate).collect();
        Some(Loudness { lufs: lufs(mean(&kept)) as f32, peak: self.peak, seconds })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, amp: f64, seconds: f64) -> Vec<f32> {
        (0..(48000.0 * seconds) as usize)
            .flat_map(|i| [(amp * (2.0 * PI * freq * i as f64 / 48000.0).sin()) as f32; 2])
            .collect()
    }
    fn peak(s: &[f32]) -> f64 {
        s.iter().fold(0.0, |m, v| (v.abs() as f64).max(m))
    }

    #[test]
    fn flat_leaves_the_samples_alone() {
        let (sound, mut s) = (Sound::default(), sine(1000.0, 0.7, 0.2));
        let before = s.clone();
        Chain::new(48000, 2).run(&sound, 0.0, &mut s);
        assert_eq!(s, before);
    }

    #[test]
    fn a_band_changes_its_own_frequency() {
        let sound = Sound::default();
        let mut gains = [0.0; 10];
        gains[5] = -12.0;
        sound.set(gains);
        for (freq, db) in [(1000.0, -12.0), (62.0, 0.0), (16000.0, 0.0)] {
            let mut s = sine(freq, 0.5, 1.0);
            let before = s[48000..].iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
            Chain::new(48000, 2).run(&sound, 0.0, &mut s);
            let power = |s: &[f32]| s[48000..].iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
            let got = 10.0 * (power(&s) / before).log10();
            assert!((got - db).abs() < 0.6, "{freq} Hz: {got} dB");
        }
    }

    #[test]
    fn boosts_never_clip() {
        for (_, gains) in PRESETS {
            let sound = Sound::default();
            sound.set(gains);
            for freq in [40.0, 100.0, 3000.0, 15000.0] {
                let mut s = sine(freq, 1.0, 0.5);
                Chain::new(48000, 2).run(&sound, 6.0, &mut s);
                assert!(peak(&s) <= 1.0, "{freq}: {}", peak(&s));
            }
        }
    }

    #[test]
    fn loudness_matches_the_standard() {
        // The standard's own check: a 997 Hz tone at -20 dBFS on both channels is -20 LUFS.
        let mut m = Meter::new(48000, 2);
        let tone = sine(997.0, 0.1, 25.0);
        m.hear(&tone[..48000]);
        assert_eq!(m.result(), None);
        m.hear(&tone);
        let l = m.result().unwrap();
        assert!((l.lufs + 20.0).abs() < 0.2, "{l:?}");
        assert!((l.level() - 6.0).abs() < 0.3);
        assert!(Loudness { lufs: -8.0, peak: 1.0, seconds: 99 }.level() == -6.0);
        assert_eq!(Loudness { lufs: -20.0, peak: 1.0, seconds: 99 }.level(), 0.0);
    }
}
