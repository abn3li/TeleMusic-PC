//! Sound output. Decoding runs on its own thread, so a slow network makes silence, not a stuck
//! audio device.
use crate::{
    sound::{Chain, Loudness, Meter, Sound},
    stream::{Stopper, StreamFile},
};
use anyhow::Result;
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, SampleRate, Source};
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel},
    },
    time::Duration,
};

const BLOCK_FRAMES: usize = 2048;
const BLOCKS: usize = 24; // about a second

pub enum Input {
    File(File),
    Stream(StreamFile),
}

#[derive(Default)]
struct Status {
    /// Which seek the sound belongs to; blocks from before it are thrown away.
    generation: AtomicU64,
    start_ms: AtomicU64,
    frames: AtomicU64,
    waiting: AtomicBool,
    finished: AtomicBool,
    error: Mutex<Option<String>>,
    /// Frames to fade out over, 0 while the song isn't on its way out.
    fade_out: AtomicU64,
    loudness: Mutex<Option<Loudness>>,
}

struct Block {
    generation: u64,
    samples: Vec<f32>, // empty: the end of the song
}

struct Format {
    channels: ChannelCount,
    rate: SampleRate,
    duration: Option<Duration>,
}

struct Pipe {
    blocks: Receiver<Block>,
    current: Vec<f32>,
    at: usize,
    silence: usize,
    counted: u16,
    channels: ChannelCount,
    rate: SampleRate,
    status: Arc<Status>,
    sound: Arc<Sound>,
    chain: Chain,
    level: f32,
    fade_in: u64,
    heard: u64,
    fading: u64,
    gain: f32,
    /// Bit-perfect: samples pass untouched.
    exact: bool,
}

/// Where a song's sound goes.
enum Out {
    /// Through Windows' mixer, with everyone else's.
    Mixed(rodio::Player),
    #[cfg(windows)]
    Exact(crate::exclusive::Exclusive),
}

impl Out {
    fn set_paused(&self, paused: bool) {
        match self {
            Out::Mixed(p) => {
                if paused {
                    p.pause()
                } else {
                    p.play()
                }
            }
            #[cfg(windows)]
            Out::Exact(e) => e.set_paused(paused),
        }
    }
    fn set_volume(&self, volume: f32) {
        match self {
            Out::Mixed(p) => p.set_volume(volume),
            #[cfg(windows)]
            Out::Exact(e) => e.set_volume(volume),
        }
    }
}

impl Pipe {
    /// How far the crossfade is, worked out once a frame.
    fn fade(&mut self) {
        use std::f32::consts::FRAC_PI_2;
        self.gain = 1.0;
        if self.heard < self.fade_in {
            self.gain = (self.heard as f32 / self.fade_in as f32 * FRAC_PI_2).sin();
        }
        self.heard += 1;
        let out = self.status.fade_out.load(Relaxed);
        if out > 0 {
            self.gain *= (self.fading.min(out) as f32 / out as f32 * FRAC_PI_2).cos();
            self.fading += 1;
        }
    }
}

impl Iterator for Pipe {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.silence > 0 {
            self.silence -= 1;
            return Some(0.0);
        }
        while self.at >= self.current.len() {
            match self.blocks.try_recv() {
                Ok(b) if b.generation != self.status.generation.load(Relaxed) => continue,
                Ok(b) if b.samples.is_empty() => {
                    self.status.finished.store(true, Relaxed);
                    return None;
                }
                Ok(mut b) => {
                    self.status.waiting.store(false, Relaxed);
                    if !self.exact {
                        self.chain.run(&self.sound, self.level, &mut b.samples);
                    }
                    (self.current, self.at) = (b.samples, 0);
                }
                Err(TryRecvError::Empty) => {
                    self.status.waiting.store(true, Relaxed);
                    // A whole number of frames, or left and right would swap.
                    self.silence = self.channels.get() as usize * 256 - 1;
                    return Some(0.0);
                }
                Err(TryRecvError::Disconnected) => {
                    self.status.finished.store(true, Relaxed);
                    return None;
                }
            }
        }
        if self.counted == 0 {
            self.fade();
        }
        let sample = if self.exact { self.current[self.at] } else { self.current[self.at] * self.gain };
        self.at += 1;
        self.counted += 1;
        if self.counted == self.channels.get() {
            self.counted = 0;
            self.status.frames.fetch_add(1, Relaxed);
        }
        Some(sample)
    }
}

impl Source for Pipe {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.channels
    }
    fn sample_rate(&self) -> SampleRate {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

struct Track {
    status: Arc<Status>,
    format: Receiver<Format>,
    blocks: Option<Receiver<Block>>,
    seeks: Sender<(u64, Duration)>,
    stopper: Option<Stopper>,
    playing: Option<(Out, u32)>,
    duration: Option<Duration>,
    fade_in: Duration,
    level: f32,
    channels: u16,
}

impl Drop for Track {
    fn drop(&mut self) {
        if let Some(s) = &self.stopper {
            s.stop();
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct Now {
    pub position: Duration,
    pub duration: Option<Duration>,
    pub loading: bool,
    pub finished: bool,
    pub error: Option<String>,
    /// The error is the sound device's, not the song's.
    pub no_device: bool,
}

pub struct Player {
    device: Option<MixerDeviceSink>,
    device_lost: Arc<AtomicBool>,
    track: Option<Track>,
    /// The song before, still fading out.
    leaving: Option<(Track, Duration)>,
    pub sound: Arc<Sound>,
    paused: bool,
    volume: f32,
    /// Bit-perfect output is wanted.
    pub exact: bool,
    /// Why the song playing isn't, if it was wanted.
    pub inexact: Option<String>,
}

impl Player {
    pub fn new() -> Self {
        Self {
            device: None,
            device_lost: Arc::default(),
            track: None,
            leaving: None,
            sound: Arc::default(),
            paused: false,
            volume: 1.0,
            exact: false,
            inexact: None,
        }
    }

    fn open_device(&mut self) -> Result<()> {
        if self.device.is_none() || self.device_lost.load(Relaxed) {
            self.device = None;
            self.leaving = None;
            let lost: Arc<AtomicBool> = Arc::default();
            self.device_lost = lost.clone();
            let mut device = DeviceSinkBuilder::from_default_device()?
                .with_error_callback(move |_| lost.store(true, Relaxed))
                .open_sink_or_fallback()?;
            device.log_on_drop(false);
            self.device = Some(device);
        }
        Ok(())
    }

    /// True once the output went away (headphones unplugged): play the song again to go on.
    pub fn device_lost(&self) -> bool {
        self.track.is_some() && self.device_lost.load(Relaxed)
    }

    pub fn play(&mut self, input: Input, extension: &str, from: Duration, level: f32) -> Result<()> {
        self.track = None;
        self.inexact = None;
        if self.exact {
            // The mixer's own hold on the device would be in the way.
            self.leaving = None;
            self.device = None;
        } else {
            self.open_device()?;
        }
        let status = Arc::new(Status::default());
        status.start_ms.store(from.as_millis() as u64, Relaxed);
        let (format_tx, format) = channel();
        let (block_tx, blocks) = sync_channel(BLOCKS);
        let (seeks, seek_rx) = channel();
        let stopper = match &input {
            Input::Stream(s) => Some(s.stopper()),
            Input::File(_) => None,
        };
        let (st, ext) = (status.clone(), extension.to_owned());
        std::thread::Builder::new().name("decoder".into()).spawn(move || {
            let result = match input {
                Input::File(f) => match f.metadata().map(|m| m.len()) {
                    Ok(len) => decode(BufReader::new(f), len, &ext, from, format_tx, block_tx, seek_rx, &st),
                    Err(e) => Err(e.into()),
                },
                Input::Stream(s) => {
                    let len = s.len();
                    decode(BufReader::new(s), len, &ext, from, format_tx, block_tx, seek_rx, &st)
                }
            };
            if let Err(e) = result {
                *st.error.lock().unwrap() = Some(format!("{e:#}"));
            }
        })?;
        self.track = Some(Track {
            status,
            format,
            blocks: Some(blocks),
            seeks,
            stopper,
            playing: None,
            duration: None,
            fade_in: self.leaving.as_ref().map_or(Duration::ZERO, |l| l.1),
            level,
            channels: 0,
        });
        Ok(())
    }

    /// The device for this song only, or None with the reason kept.
    #[cfg(windows)]
    fn open_alone(&mut self, f: &Format) -> Option<impl FnOnce(Pipe) -> Out + use<>> {
        self.device_lost = Arc::default();
        match crate::exclusive::Exclusive::open(
            f.rate.get(),
            f.channels.get(),
            self.volume,
            self.paused,
            self.device_lost.clone(),
        ) {
            Ok(mut e) => Some(move |pipe| {
                e.play(Box::new(pipe));
                Out::Exact(e)
            }),
            Err(e) => {
                self.inexact = Some(format!("{e:#}"));
                None
            }
        }
    }

    #[cfg(not(windows))]
    fn open_alone(&mut self, _: &Format) -> Option<fn(Pipe) -> Out> {
        self.inexact = Some("Only on Windows".into());
        None
    }

    /// Call often: starts the sound once the song's format is known, and says where it is.
    pub fn poll(&mut self) -> Now {
        let arrived = self.track.as_ref().filter(|t| t.playing.is_none()).and_then(|t| t.format.try_recv().ok());
        if let Some(f) = arrived {
            let alone = if self.exact { self.open_alone(&f) } else { None };
            // Better heard through the mixer than not at all.
            if alone.is_none()
                && let Err(e) = self.open_device()
            {
                return Now { error: Some(format!("{e:#}")), no_device: true, ..Default::default() };
            }
            let Some(t) = &mut self.track else { return Now::default() };
            let pipe = Pipe {
                exact: alone.is_some(),
                blocks: t.blocks.take().expect("the format arrives once"),
                current: vec![],
                at: 0,
                silence: 0,
                counted: 0,
                channels: f.channels,
                rate: f.rate,
                status: t.status.clone(),
                sound: self.sound.clone(),
                chain: Chain::new(f.rate.get(), f.channels.get() as usize),
                level: t.level,
                fade_in: (t.fade_in.as_secs_f64() * f.rate.get() as f64) as u64,
                heard: 0,
                fading: 0,
                gain: 1.0,
            };
            let out = match (alone, &self.device) {
                (Some(alone), _) => alone(pipe),
                (None, Some(device)) => {
                    let out = rodio::Player::connect_new(device.mixer());
                    out.set_volume(self.volume);
                    if self.paused {
                        out.pause();
                    }
                    out.append(pipe);
                    Out::Mixed(out)
                }
                (None, None) => return Now::default(),
            };
            t.channels = f.channels.get();
            t.duration = f.duration;
            t.playing = Some((out, f.rate.get()));
        }
        let Some(t) = &self.track else { return Now::default() };
        let s = &t.status;
        // The old song starts to go only once the new one can be heard.
        if let Some((old, over)) = &self.leaving {
            if old.status.finished.load(Relaxed) || old.status.error.lock().unwrap().is_some() {
                self.leaving = None;
            } else if s.frames.load(Relaxed) > 0 && old.status.fade_out.load(Relaxed) == 0 {
                let rate = old.playing.as_ref().map_or(48000, |p| p.1);
                old.status.fade_out.store((over.as_secs_f64() * rate as f64) as u64, Relaxed);
            } else if s.frames.load(Relaxed) as f64
                > over.as_secs_f64() * t.playing.as_ref().map_or(48000, |p| p.1) as f64
            {
                self.leaving = None;
            }
        }
        let played = t.playing.as_ref().map_or(0, |(_, rate)| s.frames.load(Relaxed) * 1000 / *rate as u64);
        Now {
            position: Duration::from_millis(s.start_ms.load(Relaxed) + played),
            duration: t.duration,
            loading: t.playing.is_none() || s.waiting.load(Relaxed),
            finished: s.finished.load(Relaxed),
            error: s.error.lock().unwrap().clone(),
            no_device: false,
        }
    }

    pub fn seek(&mut self, to: Duration) {
        let Some(t) = &self.track else { return };
        let generation = t.status.generation.fetch_add(1, Relaxed) + 1;
        t.status.frames.store(0, Relaxed);
        t.status.start_ms.store(to.as_millis() as u64, Relaxed);
        _ = t.seeks.send((generation, to));
    }

    fn outputs(&self) -> impl Iterator<Item = &Out> {
        let tracks = self.track.iter().chain(self.leaving.iter().map(|l| &l.0));
        tracks.filter_map(|t| t.playing.as_ref()).map(|p| &p.0)
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        for out in self.outputs() {
            out.set_paused(paused);
        }
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
        for out in self.outputs() {
            out.set_volume(volume);
        }
    }

    pub fn stop(&mut self) {
        self.track = None;
        self.leaving = None;
    }

    /// The song goes on, and fades out over the next one.
    pub fn hand_over(&mut self, over: Duration) {
        self.leaving = self.track.take().map(|t| (t, over));
    }

    /// Whether the song before still sounds under this one.
    #[cfg(debug_assertions)]
    pub fn fading(&self) -> bool {
        self.leaving.is_some()
    }

    pub fn loudness(&self) -> Option<Loudness> {
        *self.track.as_ref()?.status.loudness.lock().unwrap()
    }

    /// (the song's rate and channels, the output's rate, the level applied)
    pub fn path(&self) -> Option<(u32, u16, u32, f32)> {
        let t = self.track.as_ref()?;
        let rate = t.playing.as_ref()?.1;
        let out = if self.is_exact() { rate } else { self.device.as_ref()?.config().sample_rate().get() };
        Some((rate, t.channels, out, t.level))
    }

    /// Whether the song playing has the device to itself.
    pub fn is_exact(&self) -> bool {
        self.track.as_ref().and_then(|t| t.playing.as_ref()).is_some_and(|p| !matches!(p.0, Out::Mixed(_)))
    }
}

#[allow(clippy::too_many_arguments)]
fn decode<R: Read + Seek + Send + Sync + 'static>(
    data: R,
    len: u64,
    extension: &str,
    from: Duration,
    format: Sender<Format>,
    blocks: SyncSender<Block>,
    seeks: Receiver<(u64, Duration)>,
    status: &Status,
) -> Result<()> {
    let mut song = Decoder::builder()
        .with_data(crate::early::Early::new(data, len)?)
        .with_byte_len(len)
        .with_hint(extension)
        .build()?;
    if !from.is_zero() {
        song.try_seek(from)?;
    }
    let (channels, rate) = (song.channels(), song.sample_rate());
    if format.send(Format { channels, rate, duration: song.total_duration() }).is_err() {
        return Ok(());
    }
    let mut generation = 0;
    let mut meter = Meter::new(rate.get(), channels.get() as usize);
    let mut parts = 0;
    let size = BLOCK_FRAMES * channels.get() as usize;
    let mut ended = false;
    loop {
        // After the end, only a seek back brings more.
        let mut request = if ended { seeks.recv().ok() } else { seeks.try_recv().ok() };
        if ended && request.is_none() {
            return Ok(());
        }
        while let Ok(newer) = seeks.try_recv() {
            request = Some(newer);
        }
        if let Some((g, to)) = request {
            generation = g;
            status.finished.store(false, Relaxed);
            song.try_seek(to)?;
        }
        let samples: Vec<f32> = song.by_ref().take(size).collect();
        ended = samples.len() < size;
        meter.hear(&samples);
        parts += 1;
        if ended || parts % 64 == 0 {
            *status.loudness.lock().unwrap() = meter.result();
        }
        if !samples.is_empty() && blocks.send(Block { generation, samples }).is_err() {
            return Ok(());
        }
        if ended && blocks.send(Block { generation, samples: vec![] }).is_err() {
            return Ok(());
        }
    }
}

/// Length and tags of a file on this PC.
pub fn read_tags(path: &Path) -> Result<crate::db::NewSong> {
    use lofty::{
        file::{AudioFile, TaggedFileExt},
        tag::Accessor,
    };
    let file = lofty::read_from_path(path)?;
    let tag = file.primary_tag().or(file.first_tag());
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let text = |v: Option<std::borrow::Cow<str>>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    Ok(crate::db::NewSong {
        key: path.to_string_lossy().into_owned(),
        title: text(tag.and_then(|t| t.title())).unwrap_or(stem),
        artist: text(tag.and_then(|t| t.artist())).unwrap_or_else(|| "Unknown artist".into()),
        album: text(tag.and_then(|t| t.album())).unwrap_or_default(),
        duration: file.properties().duration().as_secs() as i64,
        // Loaded from inside the file, see art.rs.
        art: if tag.is_some_and(|t| t.picture_count() > 0) { format!("tag:{}", path.display()) } else { String::new() },
        size: std::fs::metadata(path).map_or(0, |m| m.len() as i64),
        mime: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{self, Origin};

    fn wait(p: &mut Player, what: &str, ok: impl Fn(&Now) -> bool) -> Now {
        let start = std::time::Instant::now();
        loop {
            let now = p.poll();
            assert!(now.error.is_none(), "{what}: {now:?}");
            if ok(&now) {
                return now;
            }
            assert!(start.elapsed() < Duration::from_secs(12), "{what} took too long: {now:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // The old song fades and goes, the new one is heard: cargo test -- --ignored
    #[test]
    #[ignore]
    fn one_song_fades_into_the_next() {
        let file = std::env::temp_dir().join(format!("telemusic-cross-{}.wav", std::process::id()));
        let made = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "sine=d=12", "-ac", "2"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(made.success());
        let mut p = Player::new();
        p.set_volume(0.0);
        let open = || Input::File(File::open(&file).unwrap());
        p.play(open(), "wav", Duration::ZERO, 0.0).unwrap();
        wait(&mut p, "first", |n| n.position > Duration::from_millis(400));
        p.hand_over(Duration::from_secs(1));
        assert!(p.leaving.is_some());
        p.play(open(), "wav", Duration::ZERO, 0.0).unwrap();
        wait(&mut p, "both", |n| n.position > Duration::from_millis(300));
        assert!(p.leaving.as_ref().is_some_and(|l| l.0.status.fade_out.load(Relaxed) > 0));
        wait(&mut p, "second", |n| n.position > Duration::from_millis(1300));
        assert!(p.leaving.is_none());
        assert!(p.path().is_some_and(|x| x.0 == 44100 && x.1 == 2));
        p.stop();
        _ = std::fs::remove_file(file);
    }

    // Takes the sound device over for two seconds, silent: cargo test -- --ignored
    #[test]
    #[ignore]
    fn plays_straight_to_the_device() {
        let file = std::env::temp_dir().join(format!("telemusic-exact-{}.wav", std::process::id()));
        for rate in ["48000", "44100"] {
            let made = std::process::Command::new("ffmpeg")
                .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "anullsrc=cl=stereo", "-t", "3", "-ar", rate])
                .arg(&file)
                .status()
                .unwrap();
            assert!(made.success());
            let mut p = Player::new();
            p.exact = true;
            p.play(Input::File(File::open(&file).unwrap()), "wav", Duration::ZERO, 0.0).unwrap();
            let from = std::time::Instant::now();
            wait(&mut p, "exact", |n| n.position > Duration::from_millis(800));
            println!(
                "{rate}: exact {}, {:?}, path {:?}, 800 ms took {:?}",
                p.is_exact(),
                p.inexact,
                p.path(),
                from.elapsed()
            );
            p.set_paused(true);
            std::thread::sleep(Duration::from_millis(60));
            let at = p.poll().position;
            std::thread::sleep(Duration::from_millis(150));
            assert_eq!(p.poll().position, at);
            if rate == "48000" {
                // A longer pause gives the device back, and going on takes it again.
                let busy = || crate::exclusive::Exclusive::open(48000, 2, 1.0, true, Arc::default()).is_err();
                assert!(p.is_exact() && busy());
                std::thread::sleep(Duration::from_millis(2400));
                assert!(!busy() && !p.device_lost());
            }
            p.set_paused(false);
            wait(&mut p, "going on", |n| n.position > at + Duration::from_millis(200));
            p.seek(Duration::from_millis(2500));
            wait(&mut p, "end", |n| n.finished);
            assert!(!p.device_lost());
            p.stop();
        }
        _ = std::fs::remove_file(file);
    }

    // Needs ffmpeg and a sound device (silent): cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn every_format_plays_and_seeks_while_arriving() {
        let dir = std::env::temp_dir().join(format!("telemusic-formats-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut runs = vec![];
        for (name, codec) in [
            ("a.mp3", "libmp3lame"),
            ("b.flac", "flac"),
            ("c.m4a", "aac"),
            ("d.m4a", "alac"),
            ("e.ogg", "libvorbis"),
            ("f.wav", "pcm_s16le"),
        ] {
            let file = dir.join(name);
            let made = std::process::Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "anoisesrc=d=40:a=0.1",
                    "-ac",
                    "2",
                    "-c:a",
                    codec,
                ])
                .arg(&file)
                .status()
                .unwrap();
            assert!(made.success());
            let bytes = std::fs::read(&file).unwrap();
            let s =
                stream::open(Origin::Bytes(bytes, Duration::from_millis(40)), dir.join(format!("{name}.kept")), |_| {})
                    .await
                    .unwrap();
            runs.push(tokio::task::spawn_blocking(move || {
                let what = format!("{name} {codec}");
                let mut p = Player::new();
                p.set_volume(0.0);
                p.play(Input::Stream(s), name.rsplit('.').next().unwrap(), Duration::ZERO, 0.0).unwrap();
                wait(&mut p, &what, |n| n.position > Duration::from_millis(500));
                p.seek(Duration::from_secs(20));
                wait(&mut p, &what, |n| !n.loading && n.position > Duration::from_millis(20_300));
                // Back to the start, then to the end, which has to be noticed.
                p.seek(Duration::from_secs(2));
                wait(&mut p, &what, |n| {
                    !n.loading && n.position > Duration::from_millis(2_200) && n.position < Duration::from_secs(10)
                });
                p.seek(Duration::from_secs(38));
                let end = wait(&mut p, &what, |n| n.finished);
                println!("{what}: ended at {:?} of {:?}", end.position, end.duration);
                assert!(
                    end.position > Duration::from_secs(39) && end.position < Duration::from_secs(41),
                    "{what}: {end:?}"
                );
            }));
        }
        for r in runs {
            r.await.unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
