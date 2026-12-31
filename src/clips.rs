//! Moving covers, from two places: Apple Music's motion artwork, which is asked about the song by
//! name, and a list kept by people, which is fetched whole, so that one isn't told what's playing.
//! Clips are kept on disk and drawn by Windows' own video decoder.
use crate::{Core, addons, apple, art::Pixels, db::Song, on_ui, web};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use slint::Image;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};

const LIST: &str = "https://vivimusicanvas.mkmdevilmi.workers.dev/canvas.json";
const MOST: usize = 60 << 20;
const MOST_TEXT: usize = 16 << 20;
const KEPT: u64 = 300 << 20;
/// Seconds to wait before asking again, when a source was busy or the network was away.
const AGAIN: [u64; 4] = [15, 45, 120, 300];

#[derive(Default)]
struct Knobs {
    stop: AtomicBool,
    paused: AtomicBool,
}

/// A clip on show; dropped, it stops.
struct Clip(Arc<Knobs>);

impl Drop for Clip {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
    }
}

#[derive(Default)]
pub struct State {
    pub on: bool,
    song: i64,
    /// Counts the times a cover came on screen, so a late answer for an earlier one is dropped.
    visit: u64,
    clip: Option<Clip>,
}

async fn text(http: &reqwest::Client, url: &str) -> Result<String> {
    if !url.starts_with("https://") {
        bail!("not a safe link");
    }
    Ok(String::from_utf8(web::get(http, web::outside(url)?, MOST_TEXT, Duration::from_secs(20)).await?)?)
}

/// The list, a day old at most.
async fn list(http: &reqwest::Client, folder: &Path) -> Result<Value> {
    let file = folder.join("list.json");
    let old =
        std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    if old.is_some_and(|o| o < Duration::from_secs(24 * 3600))
        && let Ok(v) = serde_json::from_slice(&std::fs::read(&file)?)
    {
        return Ok(v);
    }
    let t = text(http, LIST).await?;
    let v = serde_json::from_str(&t)?;
    std::fs::create_dir_all(folder)?;
    std::fs::write(file, t)?;
    Ok(v)
}

fn pick(list: &Value, title: &str, artist: &str) -> Option<String> {
    let of = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    list["items"]
        .as_array()?
        .iter()
        .find(|i| addons::same_song(title, artist, &of(i, "song"), &of(i, "artist")))
        .map(|i| of(i, "url"))
        .filter(|u| u.starts_with("https://"))
}

/// From a stream's list of sizes, the one that suits a cover: H.264, up to 800 pixels, the lightest of those.
fn size(master: &str) -> Option<String> {
    let mut found: Vec<(i64, i64, &str)> = vec![];
    let mut lines = master.lines().map(str::trim).filter(|l| !l.is_empty());
    while let Some(l) = lines.next() {
        let Some(about) = l.strip_prefix("#EXT-X-STREAM-INF:") else { continue };
        let of = |k: &str| about.split(k).nth(1);
        let wide = of("RESOLUTION=").and_then(|r| r.split('x').next()?.parse().ok()).unwrap_or(0);
        let rate = of(",BANDWIDTH=").and_then(|r| r.split(',').next()?.parse::<i64>().ok()).unwrap_or(i64::MAX);
        if let Some(url) = lines.next().filter(|_| about.contains("avc1") && (1..=800).contains(&wide)) {
            found.push((wide, -rate, url));
        }
    }
    found.into_iter().max_by_key(|f| (f.0, f.1)).map(|f| f.2.to_owned())
}

/// The files a stream is made of, in order: its beginning, then its parts.
fn parts(playlist: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in playlist.lines().map(str::trim) {
        let url = match l.strip_prefix("#EXT-X-MAP:") {
            Some(m) => m.split("URI=\"").nth(1).and_then(|u| u.split('"').next()),
            None => Some(l).filter(|l| !l.is_empty() && !l.starts_with('#')),
        };
        // Parts of one file are named again and again, with where each starts.
        if let Some(u) = url.filter(|u| !out.iter().any(|o| o == u)) {
            out.push(u.to_owned());
        }
    }
    out
}

/// The clip's file, downloaded once.
async fn fetch(http: &reqwest::Client, folder: &Path, url: &str) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let name: String = Sha256::digest(url.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect();
    let to = folder.join(format!("{name}.mp4"));
    if to.is_file() {
        return Ok(to);
    }
    let base = reqwest::Url::parse(url)?;
    let files = if base.path().ends_with(".m3u8") {
        let first = text(http, url).await?;
        let (at, playlist) = match size(&first) {
            Some(u) => {
                let at = base.join(&u)?;
                let t = text(http, at.as_str()).await?;
                (at, t)
            }
            None => (base, first),
        };
        parts(&playlist).iter().map(|p| at.join(p).map(String::from)).collect::<Result<Vec<_>, _>>()?
    } else {
        vec![url.to_owned()]
    };
    let mut all = vec![];
    for f in files {
        if !f.starts_with("https://") {
            bail!("not a safe link");
        }
        let mut r = http.get(web::outside(&f)?).timeout(Duration::from_secs(120)).send().await?.error_for_status()?;
        while let Some(part) = r.chunk().await? {
            all.extend_from_slice(&part);
            if all.len() > MOST {
                bail!("too big");
            }
        }
    }
    tidy(folder);
    let part = to.with_extension("part");
    std::fs::write(&part, all)?;
    std::fs::rename(part, &to)?;
    Ok(to)
}

/// Old clips make room.
fn tidy(folder: &Path) {
    let mut all: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "mp4"))
        .filter_map(|f| Some((f.metadata().ok()?, f.path())))
        .filter_map(|(m, p)| Some((m.modified().ok()?, m.len(), p)))
        .collect();
    all.sort();
    let mut size: u64 = all.iter().map(|f| f.1).sum();
    for (_, len, path) in all {
        if size > KEPT && std::fs::remove_file(path).is_ok() {
            size -= len;
        }
    }
}

/// Plays a file round and round, giving each picture when it's due.
#[cfg(windows)]
fn show(file: &Path, k: &Knobs, mut give: impl FnMut(Pixels)) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            Media::MediaFoundation::*,
            System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT},
        },
        core::{GUID, PCWSTR},
    };
    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut play = || -> Result<()> {
        // SAFETY: COM and Media Foundation run while this does; a buffer is only read while locked,
        // within the length it gives.
        unsafe {
            let mut about = None;
            MFCreateAttributes(&mut about, 1)?;
            let about = about.context("No attributes")?;
            about.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromURL(PCWSTR(path.as_ptr()), &about)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(VIDEO, None, &kind)?;
            let given = reader.GetCurrentMediaType(VIDEO)?;
            let whole = given.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((whole >> 32) as usize, whole as u32 as usize);
            let stride = given.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w as i32 * 4, |s| s as i32);
            let row = stride.unsigned_abs() as usize;
            if w == 0 || h == 0 || w * h > 4096 * 4096 || row < w * 4 {
                bail!("an odd size");
            }
            let mut from = Instant::now();
            while !k.stop.load(Relaxed) {
                if k.paused.load(Relaxed) {
                    let t = Instant::now();
                    std::thread::sleep(Duration::from_millis(100));
                    from += t.elapsed();
                    continue;
                }
                let (mut flags, mut at, mut sample) = (0u32, 0i64, None);
                reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut at), Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    // Round again. Nothing shown at all would spin here.
                    if from.elapsed() < Duration::from_millis(200) {
                        bail!("no pictures in it");
                    }
                    reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(0i64))?;
                    from = Instant::now();
                    continue;
                }
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(data, len as usize);
                let mut out = Pixels::new(w as u32, h as u32);
                if bytes.len() >= row * h {
                    for (y, line) in out.make_mut_slice().chunks_exact_mut(w).enumerate() {
                        let y = if stride < 0 { h - 1 - y } else { y };
                        for (px, c) in line.iter_mut().zip(bytes[y * row..][..w * 4].as_chunks::<4>().0) {
                            *px = slint::Rgba8Pixel { r: c[2], g: c[1], b: c[0], a: 255 };
                        }
                    }
                }
                buffer.Unlock()?;
                let due = Duration::from_nanos(at.max(0) as u64 * 100);
                std::thread::sleep(due.saturating_sub(from.elapsed()).min(Duration::from_secs(1)));
                give(out);
            }
            Ok(())
        }
    };
    // SAFETY: each start is undone once everything made in between is gone.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let r = MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(anyhow::Error::from).and_then(|()| {
            let r = play();
            _ = MFShutdown();
            r
        });
        CoUninitialize();
        r
    }
}

#[cfg(not(windows))]
fn show(_: &Path, _: &Knobs, _: impl FnMut(Pixels)) -> Result<()> {
    bail!("Only on Windows")
}

/// Where to look, in turn: the song's own clip at Apple first, then the list. One source being
/// down doesn't stop the other, and a clip that won't arrive gives way to the next link.
async fn find(http: reqwest::Client, folder: PathBuf, song: Song) -> Result<Option<PathBuf>> {
    let (mut links, mut unsure) = (vec![], None);
    match apple::find(&http, &folder, &song).await {
        Ok(Some((url, other))) => links.extend([Some(url), other].into_iter().flatten()),
        Ok(None) => {}
        Err(e) => {
            if cfg!(debug_assertions) {
                println!("apple: {e:#}");
            }
            unsure = Some(e);
        }
    }
    let list = list(&http, &folder).await;
    if let Ok(list) = &list
        && let Some(url) = pick(list, &song.title, &song.artist)
    {
        links.push(url);
    }
    for url in &links {
        match fetch(&http, &folder, url).await {
            Ok(file) => return Ok(Some(file)),
            Err(e) if url == links.last().unwrap() => return Err(e),
            Err(_) => {}
        }
    }
    // "None" only when both said so.
    list?;
    unsure.map_or(Ok(None), Err)
}

impl Core {
    /// Called with every tick: a clip is looked for, and moves, only while its cover is on screen.
    pub fn clip_tick(&mut self) {
        use slint::ComponentHandle;
        let app = self.app();
        let seen = self.clips.on && app.get_player_open() && !app.get_vinyl() && !self.ui.window().is_minimized();
        let id = self.current.as_ref().map_or(0, |s| s.id);
        if !seen || id != self.clips.song {
            if self.clips.song != 0 {
                app.set_clip(Image::default());
            }
            self.clips.clip = None;
            self.clips.song = if seen { id } else { 0 };
            self.clips.visit += 1;
            if let Some(song) = self.current.clone().filter(|_| seen) {
                self.look_for_clip(song, 0);
            }
        }
        if let Some(c) = &self.clips.clip {
            c.0.paused.store(!self.playing, Relaxed);
        }
    }

    /// Asks for the song's clip, and again a little later if nobody answered.
    fn look_for_clip(&mut self, song: Song, tries: usize) {
        if self.offline {
            return;
        }
        let (id, visit) = (song.id, self.clips.visit);
        let work = find(self.http.clone(), self.data.join("clips"), song.clone());
        self.spawn(work, move |c, r| {
            if c.clips.visit != visit {
                return;
            }
            match r {
                Ok(Some(file)) => c.show_clip(id, file),
                Ok(None) => {}
                Err(_) => {
                    let Some(wait) = AGAIN.get(tries).map(|s| Duration::from_secs(*s)) else { return };
                    c.spawn(async move { tokio::time::sleep(wait).await }, move |c, ()| {
                        if c.clips.visit == visit {
                            c.look_for_clip(song, tries + 1);
                        }
                    });
                }
            }
        });
    }

    fn show_clip(&mut self, id: i64, file: PathBuf) {
        let k = Arc::new(Knobs::default());
        self.clips.clip = Some(Clip(k.clone()));
        std::thread::spawn(move || {
            let r = show(&file, &k, |p| {
                on_ui(move |c| {
                    if c.clips.song == id && c.clips.clip.is_some() {
                        c.app().set_clip(Image::from_rgba8(p));
                    }
                })
            });
            if let Err(e) = r {
                if cfg!(debug_assertions) {
                    println!("clip: {e:#}");
                }
                // Fetched again another time, in case it arrived broken.
                _ = std::fs::remove_file(file);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_streams() {
        let m = "#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,CODECS=\"avc1\",RESOLUTION=486x486,URI=\"i\"\n#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=5,BANDWIDTH=900,CODECS=\"avc1.6\",RESOLUTION=768x768\nbig.m3u8\n#EXT-X-STREAM-INF:X=1,BANDWIDTH=700,CODECS=\"avc1.6\",RESOLUTION=768x768\nlight.m3u8\n#EXT-X-STREAM-INF:X=1,BANDWIDTH=1,CODECS=\"hvc1\",RESOLUTION=768x768\nother.m3u8\n#EXT-X-STREAM-INF:X=1,BANDWIDTH=1,CODECS=\"avc1\",RESOLUTION=1080x1080\nhuge.m3u8\n";
        assert_eq!(size(m).as_deref(), Some("light.m3u8"));
        let p = "#EXTM3U\n#EXT-X-MAP:URI=\"a.mp4\",BYTERANGE=\"9@0\"\n#EXTINF:4,\n#EXT-X-BYTERANGE:5@9\na.mp4\n#EXTINF:4,\nb.mp4\n";
        assert_eq!((size(p), parts(p)), (None, vec!["a.mp4".to_owned(), "b.mp4".to_owned()]));
        let l = json!({"items": [{"song": "Kite", "artist": "Someone, Other", "url": "https://x/1.mp4"}, {"song": "Boat", "artist": "Someone", "url": "http://x/2.mp4"}]});
        assert_eq!(pick(&l, "Kite", "Someone").as_deref(), Some("https://x/1.mp4"));
        assert!(pick(&l, "Boat", "Someone").is_none() && pick(&l, "Kite", "Nobody").is_none());
    }

    // Fetches two clips and draws them: cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_clips_move() {
        let (http, folder) =
            (reqwest::Client::new(), std::env::temp_dir().join(format!("telemusic-clips-{}", std::process::id())));
        let l = list(&http, &folder).await.unwrap();
        for (title, artist) in [("Dracula", "Tame Impala"), ("Flowers", "Miley Cyrus")] {
            let url = pick(&l, title, artist).unwrap();
            let file = fetch(&http, &folder, &url).await.unwrap();
            let (k, mut seen, from) = (Knobs::default(), vec![], Instant::now());
            show(&file, &k, |p| {
                seen.push(p);
                if from.elapsed() > Duration::from_secs(3) {
                    k.stop.store(true, Relaxed);
                }
            })
            .unwrap();
            println!(
                "{title}: {} pictures in {:?}, {}x{}, {} KB",
                seen.len(),
                from.elapsed(),
                seen[0].width(),
                seen[0].height(),
                std::fs::metadata(&file).unwrap().len() >> 10
            );
            assert!(seen.len() > 40 && seen[0].as_bytes() != seen[40].as_bytes());
            if let Ok(d) = std::env::var("TELEMUSIC_CLIPS") {
                let p = &seen[40];
                image::save_buffer(
                    Path::new(&d).join(format!("{title}.png")),
                    p.as_bytes(),
                    p.width(),
                    p.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
