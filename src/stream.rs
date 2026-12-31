//! Plays a song while it's still arriving. The file is fetched in pieces, the one being read
//! first, so seeking ahead doesn't wait for everything before it. Complete files are kept.
use crate::{
    addons::Copy,
    telegram::{self, Telegram},
    youtube::{self, AudioLink},
};
use anyhow::{Context, Result, bail};
use grammers_client::media::Document;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

const CHUNK: usize = telegram::CHUNK;
const TRIES: u32 = 4;
const STALL: Duration = Duration::from_secs(45);

/// YouTube sometimes hands out a link that is refused after the first megabyte. A new one for the
/// same song works, so the rest is fetched through that.
pub struct YouTubeFile {
    http: reqwest::Client,
    video: String,
    size: u64,
    link: tokio::sync::Mutex<AudioLink>,
}

impl YouTubeFile {
    pub fn new(http: reqwest::Client, video: String, link: AudioLink) -> Self {
        Self { http, video, size: link.size, link: link.into() }
    }

    async fn range(&self, start: u64, end: u64) -> Result<reqwest::Response> {
        let mut link = self.link.lock().await;
        let ask = |link: &AudioLink| {
            let r = self
                .http
                .get(&link.url)
                .header("User-Agent", &link.agent)
                .header("Range", format!("bytes={start}-{end}"));
            r.timeout(Duration::from_secs(30)).send()
        };
        let mut answer = ask(&link).await?;
        if matches!(answer.status().as_u16(), 403 | 410) {
            for sure in [false, true] {
                let new = if sure {
                    youtube::audio_link_slow(&self.http, &self.video).await?
                } else {
                    youtube::audio_link(&self.http, &self.video).await?
                };
                // Pieces of two different files don't fit together.
                if new.size != self.size {
                    bail!("YouTube changed the file");
                }
                *link = new;
                answer = ask(&link).await?;
                if answer.status().is_success() {
                    break;
                }
            }
        }
        Ok(answer.error_for_status()?)
    }
}

/// An addon's file, read on in one go for as long as the pieces wanted follow each other.
pub struct AddonFile {
    copy: Copy,
    /// The answer being read, where in the file it is, and what was read past the last piece.
    flow: tokio::sync::Mutex<Option<(u64, reqwest::Response, Vec<u8>)>>,
}

impl AddonFile {
    async fn piece(&self, start: u64, want: usize, seen: &mut (dyn FnMut(usize, &[u8]) + Send)) -> Result<Vec<u8>> {
        let mut flow = self.flow.lock().await;
        // Put back only when the piece came whole.
        let going = flow.take().filter(|f| f.0 == start);
        let (_, mut answer, mut all) = match going {
            Some(f) => f,
            None => (start, self.copy.from(start).await?, vec![]),
        };
        seen(0, &all[..all.len().min(want)]);
        while all.len() < want {
            let part = tokio::time::timeout(Duration::from_secs(20), answer.chunk()).await??;
            let part = part.context("The addon's file broke off")?;
            seen(all.len(), &part[..part.len().min(want - all.len())]);
            all.extend_from_slice(&part);
        }
        let rest = all.split_off(want);
        *flow = Some((start + want as u64, answer, rest));
        Ok(all)
    }
}

pub enum Origin {
    Telegram(Arc<Telegram>, Box<Document>),
    YouTube(YouTubeFile),
    Addon(Box<AddonFile>),
    #[cfg(test)]
    Bytes(Vec<u8>, Duration),
}

impl Origin {
    pub fn addon(copy: Copy) -> Self {
        Self::Addon(Box::new(AddonFile { copy, flow: None.into() }))
    }

    async fn len(&self) -> Result<u64> {
        match self {
            Origin::Telegram(_, d) => d.size().map(|s| s as u64).context("Telegram gave no file size"),
            Origin::Addon(a) => Ok(a.copy.size),
            Origin::YouTube(y) if y.size > 0 => Ok(y.size),
            Origin::YouTube(y) => {
                let r = y.range(0, 0).await?;
                let total =
                    r.headers().get("content-range").and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok());
                total.context("YouTube gave no file size")
            }
            #[cfg(test)]
            Origin::Bytes(b, _) => Ok(b.len() as u64),
        }
    }

    /// One piece. `seen` hears of its parts as they come, with where in the piece they go.
    async fn chunk(&self, i: usize, len: u64, seen: &mut (dyn FnMut(usize, &[u8]) + Send)) -> Result<Vec<u8>> {
        let start = (i * CHUNK) as u64;
        let want = (len - start).min(CHUNK as u64);
        let bytes = match self {
            Origin::Telegram(t, d) => tokio::time::timeout(Duration::from_secs(30), t.chunk(d, i)).await??,
            Origin::Addon(a) => a.piece(start, want as usize, seen).await?,
            Origin::YouTube(y) => {
                let mut r = y.range(start, start + want - 1).await?;
                if r.status() != 206 && start > 0 {
                    bail!("The server ignored the range");
                }
                let mut all = Vec::with_capacity(want as usize);
                while let Some(part) = r.chunk().await? {
                    if (all.len() + part.len()) as u64 <= want {
                        seen(all.len(), &part);
                    }
                    all.extend_from_slice(&part);
                }
                all
            }
            #[cfg(test)]
            Origin::Bytes(b, delay) => {
                let all = &b[start as usize..(start + want) as usize];
                // In two parts, like a network.
                tokio::time::sleep(*delay / 2).await;
                seen(0, &all[..all.len() / 2]);
                tokio::time::sleep(*delay / 2).await;
                all.to_vec()
            }
        };
        if bytes.len() as u64 != want {
            bail!("Got {} bytes instead of {want}", bytes.len());
        }
        Ok(bytes)
    }
}

struct State {
    have: Vec<bool>,
    /// The piece arriving now, and how much of it can be read already.
    part: (usize, u64),
    want: usize,
    failed: Option<String>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

/// Tells one reader to give up, also while it waits.
pub struct Stopper {
    shared: Arc<Shared>,
    gone: Arc<AtomicBool>,
}

impl Stopper {
    pub fn stop(&self) {
        // Under the lock, so a reader about to wait hears of it.
        let _state = self.shared.state.lock().unwrap();
        self.gone.store(true, Relaxed);
        self.shared.changed.notify_all();
    }
    /// The part of the file that can be read on from here without waiting; 1 when it lasts to
    /// the end.
    pub fn ahead(&self) -> f64 {
        let s = self.shared.state.lock().unwrap();
        let left = s.have.len() - s.want.min(s.have.len());
        let here = s.have[s.want..].iter().take_while(|h| **h).count();
        if here == left { 1.0 } else { here as f64 / s.have.len() as f64 }
    }
}

/// The download ends with its last reader.
struct Wanted(Arc<Shared>);

impl Drop for Wanted {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().closed = true;
        self.0.changed.notify_all();
    }
}

pub struct StreamFile {
    shared: Arc<Shared>,
    file: Arc<File>,
    pos: u64,
    len: u64,
    gone: Arc<AtomicBool>,
    wanted: Arc<Wanted>,
    /// Where the last jump went, and whether it's only to look around.
    jumped: u64,
    looking: Arc<AtomicBool>,
}

/// Reads at a place without moving the file's own, which several readers share.
fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, buf, at);
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, buf, at);
}

impl StreamFile {
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn stopper(&self) -> Stopper {
        Stopper { shared: self.shared.clone(), gone: self.gone.clone() }
    }
    /// Another reader of the same file, from its start.
    pub fn again(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            file: self.file.clone(),
            pos: 0,
            len: self.len,
            gone: Arc::default(),
            wanted: self.wanted.clone(),
            jumped: 0,
            looking: Arc::default(),
        }
    }
    /// For the search of a place that's here already. A FLAC is searched by jumps that begin at the
    /// middle of the file, which would each wait for a part that isn't needed. While this is on
    /// such a jump lands at the end of what's here: also too far, which is all the search asks.
    pub fn look(&self) {
        self.looking.store(true, Relaxed);
    }
    /// Turned off once the place is found.
    pub fn looking(&self) -> Arc<AtomicBool> {
        self.looking.clone()
    }
    /// How much is here without a gap, from the start.
    pub fn arrived(&self) -> u64 {
        let whole = self.shared.state.lock().unwrap().have.iter().take_while(|h| **h).count();
        (whole as u64 * CHUNK as u64).min(self.len)
    }
    /// How much is here in all, also past a gap.
    pub fn got(&self) -> u64 {
        let pieces = self.shared.state.lock().unwrap().have.iter().filter(|h| **h).count();
        (pieces as u64 * CHUNK as u64).min(self.len)
    }
    pub fn failed(&self) -> bool {
        self.shared.state.lock().unwrap().failed.is_some()
    }
}

impl Read for StreamFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / CHUNK as u64) as usize;
        let mut state = self.shared.state.lock().unwrap();
        if self.looking.load(Relaxed) && !state.have[i] {
            let front = state.have.iter().take_while(|h| **h).count() as u64 * CHUNK as u64;
            let instead = front.saturating_sub(CHUNK as u64 / 2) + (self.pos - self.jumped);
            if self.pos >= self.jumped && instead < front {
                drop(state);
                let n = buf.len().min((front - instead).min(self.len - self.pos) as usize);
                let n = read_at(&self.file, &mut buf[..n], instead)?;
                self.pos += n as u64;
                return Ok(n);
            }
        }
        state.want = i;
        let inside = self.pos % CHUNK as u64;
        while !state.have[i] && !(state.part.0 == i && state.part.1 > inside) {
            if self.gone.load(Relaxed) {
                return Err(io::Error::other("stopped"));
            }
            if let Some(e) = &state.failed {
                return Err(io::Error::other(e.clone()));
            }
            let (s, wait) = self.shared.changed.wait_timeout(state, STALL).unwrap();
            state = s;
            if wait.timed_out() && !state.have[i] && !(state.part.0 == i && state.part.1 > inside) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "The song stopped arriving"));
            }
        }
        let there = if state.have[i] { CHUNK as u64 } else { state.part.1 };
        drop(state);
        let end = (i as u64 * CHUNK as u64 + there).min(self.len);
        let n = buf.len().min((end - self.pos) as usize);
        let n = read_at(&self.file, &mut buf[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for StreamFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(d) => self.len as i64 + d,
            SeekFrom::Current(d) => self.pos as i64 + d,
        };
        self.pos = u64::try_from(to).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.jumped = self.pos;
        Ok(self.pos)
    }
}

/// Starts fetching into `dest` and returns a reader at once. `done` runs when the whole file is there.
pub async fn open(origin: Origin, dest: PathBuf, done: impl FnOnce(PathBuf) + Send + 'static) -> Result<StreamFile> {
    let len = origin.len().await?;
    if len == 0 {
        bail!("The file is empty");
    }
    // Its own name each time: the same song can be playing and downloading at once.
    let part = part_name(&dest);
    let out = File::create(&part)?;
    out.set_len(len)?;
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            have: vec![false; len.div_ceil(CHUNK as u64) as usize],
            part: (0, 0),
            want: 0,
            failed: None,
            closed: false,
        }),
        changed: Condvar::new(),
    });
    let reader = StreamFile {
        shared: shared.clone(),
        file: File::open(&part)?.into(),
        pos: 0,
        len,
        gone: Arc::default(),
        wanted: Arc::new(Wanted(shared.clone())),
        jumped: 0,
        looking: Arc::default(),
    };
    tokio::spawn(async move {
        let result = fill(&origin, &shared, out, len).await;
        match result {
            Ok(true) if std::fs::rename(&part, &dest).is_ok() => done(dest),
            Ok(_) => _ = std::fs::remove_file(&part),
            Err(e) => {
                shared.state.lock().unwrap().failed = Some(format!("{e:#}"));
                shared.changed.notify_all();
                _ = std::fs::remove_file(&part);
            }
        }
    });
    Ok(reader)
}

/// False when it was stopped before the end.
async fn fill(origin: &Origin, shared: &Shared, mut out: File, len: u64) -> Result<bool> {
    loop {
        let i = {
            let s = shared.state.lock().unwrap();
            if s.closed {
                return Ok(false);
            }
            let n = s.have.len();
            match (0..n).map(|k| (s.want + k) % n).find(|k| !s.have[*k]) {
                Some(i) => i,
                None => break,
            }
        };
        shared.state.lock().unwrap().part = (i, 0);
        let bytes = retry(origin, i, len, &mut |at, part| {
            let to = (i * CHUNK + at) as u64;
            if out.seek(SeekFrom::Start(to)).and_then(|_| out.write_all(part)).is_ok() {
                let mut s = shared.state.lock().unwrap();
                s.part.1 = s.part.1.max((at + part.len()) as u64);
                drop(s);
                shared.changed.notify_all();
            }
        })
        .await?;
        out.seek(SeekFrom::Start((i * CHUNK) as u64))?;
        out.write_all(&bytes)?;
        shared.state.lock().unwrap().have[i] = true;
        shared.changed.notify_all();
    }
    out.flush()?;
    Ok(true)
}

async fn retry(origin: &Origin, i: usize, len: u64, seen: &mut (dyn FnMut(usize, &[u8]) + Send)) -> Result<Vec<u8>> {
    let mut wait = Duration::from_millis(500);
    for _ in 1..TRIES {
        if let Ok(b) = origin.chunk(i, len, seen).await {
            return Ok(b);
        }
        tokio::time::sleep(wait).await;
        wait *= 3;
    }
    origin.chunk(i, len, seen).await
}

/// Fetches the whole file, for a download.
pub async fn save(origin: Origin, dest: &Path) -> Result<()> {
    let len = origin.len().await?;
    let part = part_name(dest);
    let result = async {
        let mut out = File::create(&part)?;
        for i in 0..len.div_ceil(CHUNK as u64) as usize {
            out.write_all(&retry(&origin, i, len, &mut |_, _| ()).await?)?;
        }
        out.sync_all()?;
        Ok(())
    }
    .await;
    if result.is_err() {
        _ = std::fs::remove_file(&part);
        return result;
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn part_name(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{:08x}.part", rand::random::<u32>()));
    dest.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Asks YouTube: cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn a_refused_link_is_replaced() {
        crate::tools::keep_in(std::env::temp_dir().join("telemusic-test-tools"));
        let video = "nx6EPle_ZrE";
        let mut link = youtube::audio_link(&reqwest::Client::new(), video).await.unwrap();
        let size = link.size;
        link.url = link.url.replace("&expire=", "&expire=1").replace("?expire=", "?expire=1");
        let http = reqwest::Client::new();
        let refused = http.get(&link.url).header("Range", "bytes=0-9").send().await.unwrap().status();
        assert_eq!(refused, 403);
        let dest = dest("refused");
        save(Origin::YouTube(YouTubeFile::new(http, video.into(), link)), &dest).await.unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), size);
        std::fs::remove_file(dest).unwrap();
    }

    fn data() -> Vec<u8> {
        (0..CHUNK * 5 + 123).map(|i| (i / 7) as u8).collect()
    }
    fn dest(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("telemusic-{}-{name}", std::process::id()))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_a_piece_while_it_arrives() {
        let d = dest("part");
        let from = std::time::Instant::now();
        let mut r = open(Origin::Bytes(data(), Duration::from_secs(1)), d, |_| ()).await.unwrap();
        tokio::task::spawn_blocking(move || {
            let mut got = vec![0; 1000];
            r.read_exact(&mut got).unwrap();
            assert!(got == data()[..1000] && from.elapsed() < Duration::from_millis(900), "{:?}", from.elapsed());
            // Past what's there, it waits for the rest.
            r.seek(SeekFrom::Start(CHUNK as u64 / 2 + 10)).unwrap();
            r.read_exact(&mut got).unwrap();
            assert!(got == data()[CHUNK / 2 + 10..][..1000] && from.elapsed() > Duration::from_millis(900));
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_whole_and_keeps_the_file() {
        let d = dest("whole");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut r = open(Origin::Bytes(data(), Duration::from_millis(5)), d.clone(), move |p| tx.send(p).unwrap())
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            let mut got = vec![];
            r.read_to_end(&mut got).unwrap();
            assert!(got == data());
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), d);
            assert!(std::fs::read(&d).unwrap() == data());
            std::fs::remove_file(d).unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_seek_ahead_skips_the_line() {
        let mut r = open(Origin::Bytes(data(), Duration::from_millis(200)), dest("seek"), |_| {}).await.unwrap();
        tokio::task::spawn_blocking(move || {
            let start = std::time::Instant::now();
            r.seek(SeekFrom::End(-100)).unwrap();
            let mut got = vec![];
            r.read_to_end(&mut got).unwrap();
            assert!(got == data()[data().len() - 100..]);
            assert!(start.elapsed() < Duration::from_millis(700), "{:?}", start.elapsed());
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_readers_share_a_download() {
        let d = dest("share");
        let first = open(Origin::Bytes(data(), Duration::from_millis(20)), d.clone(), |_| ()).await.unwrap();
        let mut second = first.again();
        // One going away leaves the download to the other.
        first.stopper().stop();
        drop(first);
        tokio::task::spawn_blocking(move || {
            let mut got = vec![];
            second.read_to_end(&mut got).unwrap();
            assert!(got == data() && second.arrived() == second.len() && second.stopper().ahead() == 1.0);
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::remove_file(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_wakes_the_reader() {
        let mut r = open(Origin::Bytes(data(), Duration::from_secs(20)), dest("stop"), |_| panic!("not complete"))
            .await
            .unwrap();
        let stop = r.stopper();
        let read = tokio::task::spawn_blocking(move || r.read(&mut [0; 10]).is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.stop();
        assert!(tokio::time::timeout(Duration::from_secs(2), read).await.unwrap().unwrap());
    }
}
