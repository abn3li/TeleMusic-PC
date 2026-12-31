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
/// One copy of a song goes over into another in this time.
const SWAP_FADE: Duration = Duration::from_millis(80);
/// Copies this far apart in length aren't the same recording.
const OTHER_LENGTH: Duration = Duration::from_secs(4);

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
    /// It fades over the same song, not another.
    even: AtomicBool,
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
    /// Silent until this other copy of the song reaches the same moment.
    after: Option<After>,
    even: bool,
}

struct After {
    other: Arc<Status>,
    /// Where this one takes over, and how long the other fades, both in the other's frames.
    frame: u64,
    over: u64,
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
        // Two different songs would dip halfway in a straight fade, one and the same would swell
        // in a curved one.
        let curve = |x: f32, even: bool| if even { x } else { (x * FRAC_PI_2).sin() };
        self.gain = 1.0;
        if self.heard < self.fade_in {
            self.gain = curve(self.heard as f32 / self.fade_in as f32, self.even);
        }
        self.heard += 1;
        let out = self.status.fade_out.load(Relaxed);
        if out > 0 {
            let left = 1.0 - self.fading.min(out) as f32 / out as f32;
            self.gain *= curve(left, self.status.even.load(Relaxed));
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
            if let Some(a) = &self.after {
                if a.other.frames.load(Relaxed) < a.frame && !a.other.finished.load(Relaxed) {
                    self.silence = self.channels.get() as usize - 1;
                    return Some(0.0);
                }
                a.other.even.store(true, Relaxed);
                a.other.fade_out.store(a.over, Relaxed);
                self.after = None;
            }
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

impl Track {
    fn place(&self) -> Duration {
        let s = &self.status;
        let played = self.playing.as_ref().map_or(0, |(_, rate)| s.frames.load(Relaxed) * 1000 / *rate as u64);
        Duration::from_millis(s.start_ms.load(Relaxed) + played)
    }
}

/// Another copy of the song playing, about to take over.
struct Coming {
    track: Track,
    at: Duration,
    /// How long the song should be, 0 when that's not known.
    length: Duration,
    /// Kept until the device is free, for bit-perfect output.
    format: Option<Format>,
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
    coming: Option<Coming>,
    /// How the last swap went, until it's asked.
    swapped: Option<Result<(), String>>,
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
            coming: None,
            swapped: None,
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
        self.coming = None;
        self.swapped = None;
        self.inexact = None;
        if self.exact {
            // The mixer's own hold on the device would be in the way.
            self.leaving = None;
            self.device = None;
        } else {
            self.open_device()?;
        }
        let fade_in = self.leaving.as_ref().map_or(Duration::ZERO, |l| l.1);
        self.track = Some(Self::load(input, extension, from, fade_in, level)?);
        Ok(())
    }

    /// Brings in another copy of the song playing, unheard until the song gets to `at`.
    /// The copy's own time for that moment is `shift` seconds further.
    pub fn swap(
        &mut self,
        input: Input,
        extension: &str,
        (at, shift): (Duration, f64),
        length: Duration,
        level: f32,
    ) -> Result<()> {
        self.coming = None;
        if self.track.is_some() && self.leaving.is_none() {
            if let Input::Stream(s) = &input
                && extension == "flac"
            {
                s.look();
            }
            let from = Duration::from_secs_f64((at.as_secs_f64() + shift).max(0.0));
            let track = Self::load(input, extension, from, SWAP_FADE, level)?;
            self.coming = Some(Coming { track, at, length, format: None });
        }
        Ok(())
    }

    /// Says once that the other copy took over, or why it can't.
    pub fn swap_result(&mut self) -> Option<Result<(), String>> {
        self.swapped.take()
    }

    pub fn swapping(&self) -> bool {
        self.coming.is_some()
    }

    /// Whether the song playing goes on for this part of it without the network.
    pub fn lasts(&self, part: f64) -> bool {
        let safe = |s: &Stopper| s.ahead() >= part.min(1.0);
        self.track.as_ref().is_some_and(|t| t.playing.is_some() && t.stopper.as_ref().is_none_or(safe))
    }

    /// Reads a song on a thread of its own.
    fn load(input: Input, extension: &str, from: Duration, fade_in: Duration, level: f32) -> Result<Track> {
        let status = Arc::new(Status::default());
        status.start_ms.store(from.as_millis() as u64, Relaxed);
        let (format_tx, format) = channel();
        let (block_tx, blocks) = sync_channel(BLOCKS);
        let (seeks, seek_rx) = channel();
        let stopper = match &input {
            Input::Stream(s) => Some(s.stopper()),
            Input::File(_) => None,
        };
        let looking = match &input {
            Input::Stream(s) => s.looking(),
            Input::File(_) => Arc::default(),
        };
        let (st, ext) = (status.clone(), extension.to_owned());
        std::thread::Builder::new().name("decoder".into()).spawn(move || {
            let result = match input {
                Input::File(f) => match f.metadata().map(|m| m.len()) {
                    Ok(len) => decode(BufReader::new(f), len, &ext, from, &looking, format_tx, block_tx, seek_rx, &st),
                    Err(e) => Err(e.into()),
                },
                Input::Stream(s) => {
                    let len = s.len();
                    decode(BufReader::new(s), len, &ext, from, &looking, format_tx, block_tx, seek_rx, &st)
                }
            };
            if let Err(e) = result {
                *st.error.lock().unwrap() = Some(format!("{e:#}"));
            }
        })?;
        Ok(Track {
            status,
            format,
            blocks: Some(blocks),
            seeks,
            stopper,
            playing: None,
            duration: None,
            fade_in,
            level,
            channels: 0,
        })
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

    /// Gives the song a way to the sound device.
    fn connect(&mut self, t: &mut Track, f: Format, after: Option<After>) -> Result<()> {
        let alone = if self.exact { self.open_alone(&f) } else { None };
        // Better heard through the mixer than not at all.
        if alone.is_none() {
            self.open_device()?;
        }
        {
            let pipe = Pipe {
                exact: alone.is_some(),
                even: after.is_some(),
                after,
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
                (None, None) => anyhow::bail!("No sound device"),
            };
            t.channels = f.channels.get();
            t.duration = f.duration;
            t.playing = Some((out, f.rate.get()));
        }
        Ok(())
    }

    /// Lets the other copy take over once it's ready and the song is there. True when it did.
    fn meet(&mut self) -> Result<bool, String> {
        let (Some(c), Some(t)) = (&mut self.coming, &self.track) else { return Ok(false) };
        if let Some(e) = c.track.status.error.lock().unwrap().clone() {
            return Err(e);
        }
        let place = t.place();
        if c.track.playing.is_some() {
            if c.track.status.frames.load(Relaxed) == 0 {
                return Ok(false);
            }
            let (c, t) = (self.coming.take(), self.track.take());
            self.leaving = t.map(|t| (t, SWAP_FADE));
            self.track = c.map(|c| c.track);
            return Ok(true);
        }
        if c.format.is_none() {
            let Ok(f) = c.track.format.try_recv() else { return Ok(false) };
            if let Some(d) = f.duration.filter(|d| !c.length.is_zero() && d.abs_diff(c.length) > OTHER_LENGTH) {
                return Err(format!("it's {} s long, not {}", d.as_secs(), c.length.as_secs()));
            }
            c.format = Some(f);
        }
        // Came too late: the caller tries again further on.
        let late = if self.exact { place > c.at + Duration::from_millis(250) } else { place + SWAP_FADE > c.at };
        let Some(rate) = t.playing.as_ref().map(|p| p.1).filter(|_| !late) else {
            self.coming = None;
            return Ok(false);
        };
        if self.exact && place < c.at {
            return Ok(false);
        }
        let started = Duration::from_millis(t.status.start_ms.load(Relaxed));
        let frames = |d: Duration| (d.as_secs_f64() * rate as f64) as u64;
        let after =
            After { other: t.status.clone(), frame: frames(c.at.saturating_sub(started)), over: frames(SWAP_FADE) };
        let Some(mut c) = self.coming.take() else { return Ok(false) };
        let Some(f) = c.format.take() else { return Ok(false) };
        if self.exact {
            // Two can't have the device to themselves: this one goes first.
            (self.track, self.device, self.inexact) = (None, None, None);
            c.track.fade_in = Duration::ZERO;
            let done = self.connect(&mut c.track, f, None);
            self.track = Some(c.track);
            return done.map(|()| true).map_err(|e| format!("{e:#}"));
        }
        self.connect(&mut c.track, f, Some(after)).map_err(|e| format!("{e:#}"))?;
        self.coming = Some(c);
        Ok(false)
    }

    /// Call often: starts the sound once the song's format is known, and says where it is.
    pub fn poll(&mut self) -> Now {
        let arrived = self.track.as_ref().filter(|t| t.playing.is_none()).and_then(|t| t.format.try_recv().ok());
        if let Some(f) = arrived
            && let Some(mut t) = self.track.take()
        {
            let done = self.connect(&mut t, f, None);
            self.track = Some(t);
            if let Err(e) = done {
                return Now { error: Some(format!("{e:#}")), no_device: true, ..Default::default() };
            }
        }
        match self.meet() {
            Ok(true) => self.swapped = Some(Ok(())),
            Ok(false) => {}
            Err(e) => {
                self.coming = None;
                self.swapped = Some(Err(e));
            }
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
        Now {
            position: t.place(),
            duration: t.duration,
            loading: t.playing.is_none() || s.waiting.load(Relaxed),
            finished: s.finished.load(Relaxed),
            error: s.error.lock().unwrap().clone(),
            no_device: false,
        }
    }

    pub fn seek(&mut self, to: Duration) {
        // It was to come in at another moment.
        self.coming = None;
        let Some(t) = &self.track else { return };
        let generation = t.status.generation.fetch_add(1, Relaxed) + 1;
        t.status.frames.store(0, Relaxed);
        t.status.start_ms.store(to.as_millis() as u64, Relaxed);
        _ = t.seeks.send((generation, to));
    }

    fn outputs(&self) -> impl Iterator<Item = &Out> {
        let tracks = self.track.iter().chain(self.leaving.iter().map(|l| &l.0));
        let tracks = tracks.chain(self.coming.iter().map(|c| &c.track));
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
        self.coming = None;
        self.swapped = None;
        self.leaving = None;
    }

    /// The song goes on, and fades out over the next one.
    pub fn hand_over(&mut self, over: Duration) {
        self.coming = None;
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
    looking: &AtomicBool,
    format: Sender<Format>,
    blocks: SyncSender<Block>,
    seeks: Receiver<(u64, Duration)>,
    status: &Status,
) -> Result<()> {
    let mut song = reader(data, len, extension)?;
    if !from.is_zero() {
        song.try_seek(from)?;
    }
    looking.store(false, Relaxed);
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

type Song<R> = Decoder<crate::early::Early<R>>;

fn reader<R: Read + Seek + Send + Sync + 'static>(data: R, len: u64, extension: &str) -> Result<Song<R>> {
    let data = crate::early::Early::new(data, len)?;
    Ok(Decoder::builder().with_data(data).with_byte_len(len).with_hint(extension).build()?)
}

/// A piece of a song in one channel, at only so many samples a second. For comparing, not hearing.
pub fn listen(input: Input, extension: &str, from: Duration, time: Duration, rate: usize) -> Result<Vec<f32>> {
    fn piece<R: Read + Seek + Send + Sync + 'static>(
        mut song: Song<R>,
        from: Duration,
        time: Duration,
        rate: usize,
    ) -> Result<Vec<f32>> {
        if !from.is_zero() {
            song.try_seek(from)?;
        }
        let (channels, step) = (song.channels().get() as usize, song.sample_rate().get() as f64 / rate as f64);
        let count = (time.as_secs_f64() * rate as f64) as usize;
        let (mut out, mut seen) = (Vec::with_capacity(count), 0usize);
        while out.len() < count {
            // The mean of what falls into each step.
            let until = ((out.len() + 1) as f64 * step) as usize;
            let (mut sum, mut n) = (0f32, 0);
            for x in song.by_ref().take((until - seen) * channels) {
                sum += x;
                n += 1;
            }
            if n < (until - seen) * channels {
                break;
            }
            seen = until;
            out.push(sum / n.max(1) as f32);
        }
        Ok(out)
    }
    match input {
        Input::File(f) => {
            let len = f.metadata()?.len();
            piece(reader(BufReader::new(f), len, extension)?, from, time, rate)
        }
        Input::Stream(s) => {
            if extension == "flac" {
                s.look();
            }
            let len = s.len();
            piece(reader(BufReader::new(s), len, extension)?, from, time, rate)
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

    // One copy takes over from another at the same moment of the song: cargo test -- --ignored
    #[test]
    #[ignore]
    fn a_better_copy_takes_over() {
        let dir = std::env::temp_dir().join(format!("telemusic-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, seconds: &str, rate: &str| {
            let file = dir.join(name);
            let args = ["-loglevel", "error", "-y", "-f", "lavfi", "-i"];
            let more = ["-ac", "2", "-ar", rate];
            let sound = format!("sine=d={seconds}");
            let made = std::process::Command::new("ffmpeg").args(args).arg(sound).args(more).arg(&file).status();
            assert!(made.unwrap().success());
            file
        };
        // Rates most sound devices take as they are.
        let (first, better) = (make("a.mp3", "20", "44100"), make("b.flac", "20", "48000"));
        let short = make("c.flac", "9", "96000");
        let open = |p: &Path| Input::File(File::open(p).unwrap());
        for exact in [false, true] {
            let mut p = Player::new();
            p.exact = exact;
            p.set_volume(0.0);
            p.play(open(&first), "mp3", Duration::ZERO, 0.0).unwrap();
            wait(&mut p, "first", |n| n.position > Duration::from_millis(500));
            let (from, clock) = (p.poll().position, std::time::Instant::now());
            let length = Duration::from_secs(20);
            p.swap(open(&short), "flac", (from + Duration::from_secs(1), 0.0), length, 0.0).unwrap();
            let done = |p: &mut Player| {
                let begun = std::time::Instant::now();
                loop {
                    let now = p.poll();
                    if let Some(r) = p.swap_result() {
                        return (now.position, r);
                    }
                    assert!(begun.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(20));
                }
            };
            let (place, why) = done(&mut p);
            assert!(why.is_err() && place < Duration::from_secs(2));
            let at = p.poll().position + Duration::from_secs(1);
            p.swap(open(&better), "flac", (at, 0.0), length, 0.0).unwrap();
            let (place, why) = done(&mut p);
            assert!(why.is_ok() && place >= at && !p.swapping(), "{why:?}");
            assert_eq!(p.path().unwrap().0, 48000);
            let end = wait(&mut p, "after", |n| n.position > at + Duration::from_millis(700));
            let off = (end.position - from).as_secs_f64() - clock.elapsed().as_secs_f64();
            println!("exact {} ({:?}): {off:.3} s off after the swap", p.is_exact(), p.inexact);
            assert!(off.abs() < if exact { 0.6 } else { 0.12 } && p.leaving.is_none(), "{off}");
            // A seek before the moment calls it off.
            p.swap(open(&better), "flac", (end.position + Duration::from_secs(2), 0.0), length, 0.0).unwrap();
            p.seek(Duration::from_secs(10));
            assert!(!p.swapping());
            wait(&mut p, "seek", |n| !n.loading && n.position > Duration::from_millis(10_200));
            p.stop();
        }
        std::fs::remove_dir_all(dir).unwrap();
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
