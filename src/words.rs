//! Where a song's words are looked for: the phone app's sources. All are asked at once, and the
//! best answer wins: timed word by word, then line by line, then plain.
use crate::{
    addons,
    db::fold,
    lyrics::{self, Line, Word},
    web, youtube,
};
use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{collections::HashSet, time::Duration};
use tokio::task::JoinHandle;

/// Lyrics as (plain, timed); either may be empty.
pub type Lyrics = (String, String);
/// What a source said: None when it never got through.
type Said = Option<Option<Lyrics>>;

/// The sources, the best first, and what they give.
pub const SOURCES: [(&str, &str); 7] = [
    ("lrc.red", "Word by word"),
    ("BetterLyrics", "Word by word when it has it"),
    ("LyricsPlus", "Word by word when it has it"),
    ("KuGou", "Line by line"),
    ("LRCLIB", "Line by line when it has it"),
    ("YouTube Music", "Plain text"),
    ("lyrics.ovh", "Plain text"),
];

const BROWSER: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";
/// No song has words this long, in bytes.
const MOST: usize = 4 << 20;
/// A source that hangs holds the others back only so long.
const WORD_WAIT: Duration = Duration::from_secs(7);
const LINE_WAIT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub title: String,
    pub artist: String,
    pub seconds: i64,
    /// Its id on YouTube, if that's where it's from.
    pub video: Option<String>,
}

/// A question under way; dropped, it stops.
struct Asked(JoinHandle<Said>, Option<Said>);

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn ask(wait: Duration, work: impl Future<Output = Option<Option<Lyrics>>> + Send + 'static) -> Asked {
    Asked(tokio::spawn(async move { tokio::time::timeout(wait, work).await.ok().flatten() }), None)
}

impl Asked {
    async fn said(&mut self) -> Said {
        if self.1.is_none() {
            self.1 = Some((&mut self.0).await.ok().flatten());
        }
        self.1.clone().flatten()
    }
}

/// None when no source has it. An error when one that couldn't be reached might.
/// Only the sources that are `on` are asked, by their place in `SOURCES`.
pub async fn find(http: &reqwest::Client, song: &Wanted, on: [bool; 7]) -> Result<Option<Lyrics>> {
    let w = tidy(song);
    macro_rules! ask {
        ($wait:expr, $source:ident, $at:expr) => {{
            let (http, w) = (http.clone(), w.clone());
            ask($wait, async move { if on[$at] { $source(&http, &w).await } else { Some(None) } })
        }};
    }
    let (mut red, mut better, mut plus) =
        (ask!(WORD_WAIT, lrc_red, 0), ask!(WORD_WAIT, better_lyrics, 1), ask!(WORD_WAIT, lyrics_plus, 2));
    let (mut lib, mut kugou) = (ask!(LINE_WAIT, lrclib, 4), ask!(LINE_WAIT, kugou, 3));
    let (mut yt, mut ovh) = (ask!(LINE_WAIT, youtube_music, 5), ask!(LINE_WAIT, lyrics_ovh, 6));

    let mut missed = false;
    let mut answer = |s: Said| {
        missed |= s.is_none();
        s.flatten()
    };
    let red = answer(red.said().await);
    if let Some(r) = red.as_ref().filter(|r| has_words(&r.1)) {
        return Ok(Some(r.clone()));
    }
    let (better, plus) = (answer(better.said().await), answer(plus.said().await));
    let mut lib_said = None;
    let mut named = vec![];
    named.extend(red);
    if better.is_some() || plus.is_some() {
        // These two don't say which song they answered with, so their words are held against
        // ones found by name.
        let found = answer(lib.said().await);
        let known = match &found {
            Some(l) => Some(text_of(l)),
            None => tokio::time::timeout(Duration::from_secs(4), yt.said())
                .await
                .ok()
                .and_then(&mut answer)
                .map(|l| text_of(&l)),
        };
        lib_said = Some(found);
        let live =
            fold(&song.title).split(|c: char| !c.is_alphanumeric()).any(|x| x == "live" || x == "لايف" || x == "حفله");
        for l in [better, plus].into_iter().flatten() {
            if same_words(&text_of(&l), known.as_deref(), &w.title) {
                // Nor which recording they timed: a concert keeps only the words.
                named.push(if live { (text_of(&l), String::new()) } else { l });
            }
        }
    }
    if let Some(l) = named.iter().find(|l| has_words(&l.1)).or_else(|| named.iter().find(|l| !l.1.is_empty())) {
        return Ok(Some(l.clone()));
    }
    let lib = match lib_said {
        Some(l) => l,
        None => answer(lib.said().await),
    };
    if let Some(l) = lib.as_ref().filter(|l| !l.1.is_empty()) {
        return Ok(Some(l.clone()));
    }
    let kugou = answer(kugou.said().await);
    if let Some(l) = kugou.or(lib).or_else(|| named.into_iter().next()) {
        return Ok(Some(l));
    }
    if let Some(l) = answer(yt.said().await) {
        return Ok(Some(l));
    }
    if let Some(l) = answer(ovh.said().await) {
        return Ok(Some(l));
    }
    if missed {
        bail!("some sources didn't answer");
    }
    Ok(None)
}

/// What one source has, by its place in `SOURCES`. None: it didn't answer.
pub async fn ask_one(http: &reqwest::Client, song: &Wanted, at: usize) -> Option<Option<Lyrics>> {
    let w = tidy(song);
    let work = async {
        match at {
            0 => lrc_red(http, &w).await,
            1 => better_lyrics(http, &w).await,
            2 => lyrics_plus(http, &w).await,
            3 => kugou(http, &w).await,
            4 => lrclib(http, &w).await,
            5 => youtube_music(http, &w).await,
            _ => lyrics_ovh(http, &w).await,
        }
    };
    tokio::time::timeout(LINE_WAIT, work).await.ok().flatten()
}

/// "Word by word, 40 lines".
pub fn describe(l: &Lyrics) -> String {
    let kind = if has_words(&l.1) {
        "Word by word"
    } else if l.1.is_empty() {
        "Plain text"
    } else {
        "Line by line"
    };
    match lyrics::parse(&l.0, &l.1).iter().filter(|l| !l.text.trim().is_empty()).count() {
        1 => format!("{kind}, 1 line"),
        n => format!("{kind}, {n} lines"),
    }
}

fn has_words(timed: &str) -> bool {
    timed.contains("]<")
}

fn text_of(l: &Lyrics) -> String {
    if !l.0.is_empty() {
        return l.0.clone();
    }
    lyrics::parse("", &l.1).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n")
}

/// The song's own name, as catalogues write it.
fn tidy(s: &Wanted) -> Wanted {
    let mut title = s.title.replace('_', " ").trim().to_owned();
    if let Some((name, ext)) = title.rsplit_once('.')
        && ["mp3", "m4a", "flac", "ogg", "wav", "aac", "opus", "webm"].contains(&ext.to_lowercase().as_str())
    {
        title = name.trim().to_owned();
    }
    let mut artist = s.artist.replace('_', " ").trim().to_owned();
    if fold(&artist) == "unknown artist" {
        artist.clear();
    }
    if let Some((first, rest)) = title.clone().split_once(" - ")
        && (artist.is_empty() || fold(first.trim()) == fold(&artist))
    {
        artist = first.trim().to_owned();
        title = rest.trim().to_owned();
    }
    title = lyrics::clean(&title);
    for word in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(at) = title.to_ascii_lowercase().find(word) {
            title.truncate(at);
        }
    }
    let bare = |t: &str| t.replace(['"', '\''], "").trim().to_owned();
    Wanted { title: bare(&title), artist: bare(&artist), seconds: s.seconds, video: s.video.clone() }
}

impl Wanted {
    /// Whether this is the song by name. A name in the other script can't be compared; there the
    /// length must agree, and only for a search's `first` answer.
    fn is(&self, title: &str, artist: &str, seconds: Option<f64>, first: bool) -> bool {
        if addons::same_song(&self.title, &self.artist, title, artist)
            || (self.artist.is_empty() && addons::same_song(&self.title, "x", title, "x"))
        {
            return true;
        }
        let near = seconds.is_some_and(|s| self.seconds > 0 && (s - self.seconds as f64).abs() <= 3.0);
        first && near && mostly_arabic(title) != mostly_arabic(&self.title)
    }

    fn times_fit(&self, seconds: Option<f64>, by: f64) -> bool {
        self.seconds == 0 || seconds.is_none_or(|s| s <= 0.0 || (s - self.seconds as f64).abs() <= by)
    }
}

fn mostly_arabic(text: &str) -> bool {
    let arabic = text.chars().filter(|c| ('\u{0600}'..='\u{06FF}').contains(c) && c.is_alphabetic()).count();
    arabic * 2 > text.chars().filter(|c| c.is_alphabetic()).count()
}

/// Whether these are the song's words: enough in common with ones known to be, or at least the
/// title's script.
fn same_words(found: &str, known: Option<&str>, title: &str) -> bool {
    let set = |t: &str| {
        fold(t)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() > 1)
            .map(str::to_owned)
            .collect::<HashSet<_>>()
    };
    let a = set(found);
    let b = known.map(set).unwrap_or_default();
    if a.is_empty() {
        return false;
    }
    if b.is_empty() {
        return !mostly_arabic(title) || mostly_arabic(found);
    }
    a.intersection(&b).count() as f32 >= 0.35 * a.len().min(b.len()) as f32
}

/// The body; Some(None) when it answered that it has nothing; None when it didn't answer.
async fn get(http: &reqwest::Client, url: &str, query: &[(&str, &str)]) -> Option<Option<String>> {
    let r = http.get(url).query(query).header("User-Agent", BROWSER).send().await.ok()?;
    match r.status().as_u16() {
        200 => Some(Some(String::from_utf8(web::read(r, MOST).await.ok()?).ok()?)),
        401 | 404 => Some(None),
        _ => None,
    }
}

async fn get_json(http: &reqwest::Client, url: &str, query: &[(&str, &str)]) -> Option<Option<Value>> {
    Some(match get(http, url, query).await? {
        Some(t) => Some(serde_json::from_str(&t).ok()?),
        None => None,
    })
}

// ---- Word by word ----

/// Apple Music's lyrics, filed by the recording's code.
async fn lrc_red(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let words = format!("{} {}", w.title, w.artist);
    let Some(found) = get_json(http, "https://lrc.red/search.json", &[("q", words.trim())]).await? else {
        return Some(None);
    };
    let hits = found["hits"].as_array().cloned().unwrap_or_default();
    let mut same: Vec<(f64, String)> = hits
        .iter()
        .filter_map(|h| {
            let long = h["duration"].as_f64();
            let ok = w.is(h["title"].as_str()?, h["artist"].as_str()?, long, false) && w.times_fit(long, 3.0);
            if !ok {
                return None;
            }
            Some(((long.unwrap_or(0.0) - w.seconds as f64).abs(), addons::valid_isrc(h["isrc"].as_str()?)?))
        })
        .collect();
    same.sort_by(|a, b| a.0.total_cmp(&b.0));
    let Some((_, code)) = same.first() else { return Some(None) };
    Some(get(http, &format!("https://lrc.red/s/{code}.ttml"), &[]).await?.and_then(|t| from_ttml(&t)))
}

async fn better_lyrics(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let long = w.seconds.to_string();
    let mut q = vec![("s", w.title.as_str()), ("a", w.artist.as_str())];
    if w.seconds > 0 {
        q.push(("d", &long));
    }
    let v = get_json(http, "https://lyrics-api.boidu.dev/getLyrics", &q).await?;
    Some(v.and_then(|v| from_ttml(v["ttml"].as_str()?)))
}

async fn lyrics_plus(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let long = w.seconds.to_string();
    let mut q = vec![("title", w.title.as_str()), ("artist", w.artist.as_str())];
    if w.seconds > 0 {
        q.push(("duration", &long));
    }
    let v = get_json(http, "https://lyricsplus.binimum.org/v2/lyrics/get", &q).await?;
    Some(v.and_then(|v| from_plus(&v, w)))
}

fn from_plus(v: &Value, w: &Wanted) -> Option<Lyrics> {
    let about = &v["metadata"];
    // The phone app doesn't use what came from there either.
    if about["source"].as_str().is_some_and(|s| s.contains("QQ")) {
        return None;
    }
    if let Some(t) = about["title"].as_str().filter(|t| !t.trim().is_empty())
        && !w.is(t, about["artist"].as_str().unwrap_or(&w.artist), None, true)
    {
        return None;
    }
    let mut lines = vec![];
    for l in v["lyrics"].as_array()? {
        let Some(at) = l["time"].as_i64() else { continue };
        let mut words = vec![];
        for s in l["syllabus"].as_array().into_iter().flatten() {
            if let (Some(from), Some(text)) = (s["time"].as_i64(), s["text"].as_str().filter(|t| !t.trim().is_empty()))
            {
                words.push(Word { from, to: from + s["duration"].as_i64().unwrap_or(0), text: text.to_owned() });
            }
        }
        let text = l["text"].as_str().unwrap_or_default().trim().to_owned();
        if !text.is_empty() || !words.is_empty() {
            let end = l["duration"].as_i64().filter(|d| *d > 0).map(|d| at + d);
            lines.push((Line { at: Some(words.first().map_or(at, |w| w.from.min(at))), text, words }, end));
        }
    }
    // Some open with who wrote it, as if sung.
    while lines.first().is_some_and(|l| is_credit(&l.0.text)) {
        lines.remove(0);
    }
    write(lines)
}

fn is_credit(text: &str) -> bool {
    let t = text.to_lowercase();
    let named = [
        "作词",
        "作曲",
        "词",
        "曲",
        "编曲",
        "制作人",
        "lyrics",
        "written",
        "composed",
        "composer",
        "producer",
        "produced",
    ]
    .iter()
    .any(|k| t.trim_start().starts_with(k));
    let slashed = text
        .chars()
        .collect::<Vec<_>>()
        .windows(3)
        .any(|c| c[1] == '/' && c[0].is_alphabetic() && c[2].is_alphabetic());
    (named && t.contains([':', '：'])) || slashed
}

/// TTML, the format Apple Music's lyrics come in.
fn from_ttml(ttml: &str) -> Option<Lyrics> {
    // Lyrics need no DTD, and the reader refuses one unless told otherwise.
    let doc = roxmltree::Document::parse(ttml).ok()?;
    let body = doc.descendants().find(|n| n.tag_name().name() == "body")?;
    let lines = body.descendants().filter(|n| n.tag_name().name() == "p").filter_map(|p| {
        let mut words = vec![];
        let mut text = String::new();
        collect(p, &mut text, &mut words);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then(|| {
            (Line { at: p.attribute("begin").and_then(clock), text, words }, p.attribute("end").and_then(clock))
        })
    });
    write(lines.collect())
}

/// Gathers an element's text and its timed words; what stands between two words goes with the first.
fn collect(e: roxmltree::Node, text: &mut String, words: &mut Vec<Word>) {
    fn between(t: &str, text: &mut String, words: &mut [Word]) {
        text.push_str(t);
        if let Some(w) = words.last_mut() {
            w.text.push_str(t);
        }
    }
    for n in e.children() {
        if n.is_text() {
            between(n.text().unwrap_or_default(), text, words);
        } else if n.is_element() {
            let from = n.attribute("begin").and_then(clock);
            if n.tag_name().name() == "br" {
                between(" ", text, words);
            } else if let (Some(from), false) = (from, n.children().any(|c| c.is_element())) {
                let t = n.text().unwrap_or_default();
                text.push_str(t);
                words.push(Word { from, to: n.attribute("end").and_then(clock).unwrap_or(0), text: t.to_owned() });
            } else {
                // The voices behind stand apart from the line.
                if n.attributes().any(|a| a.name() == "role" && a.value() == "x-bg") {
                    between(" ", text, words);
                }
                collect(n, text, words);
            }
        }
    }
}

/// "27.395", "1:07.512", "1:02:03.4", "5s"
fn clock(t: &str) -> Option<i64> {
    let mut s = 0.0;
    for part in t.trim().trim_end_matches('s').split(':') {
        s = s * 60.0 + part.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    }
    Some((s * 1000.0).round() as i64)
}

fn stamp(ms: i64) -> String {
    format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

/// Writes lines the way the phone app keeps them: "[00:01.000]<00:01.000>one <00:01.400>two<00:01.900>".
fn write(lines: Vec<(Line, Option<i64>)>) -> Option<Lyrics> {
    if lines.is_empty() {
        return None;
    }
    let sung = |l: &Line| {
        if l.text.is_empty() {
            l.words.iter().map(|w| w.text.as_str()).collect::<String>().trim().to_owned()
        } else {
            l.text.clone()
        }
    };
    let plain = lines.iter().map(|l| sung(&l.0)).collect::<Vec<_>>().join("\n");
    let mut timed: Vec<_> = lines.iter().filter_map(|(l, end)| Some((l.at?, l, *end))).collect();
    timed.sort_by_key(|l| l.0);
    let together = timed.len() > 2 && timed.iter().all(|l| l.0 == timed[0].0 && l.1.words.is_empty());
    if timed.is_empty() || timed.len() < lines.len() / 2 || together {
        return Some((plain, String::new()));
    }
    let mut out = String::new();
    for (i, (at, l, end)) in timed.iter().enumerate() {
        out += &format!("[{}]", stamp(*at));
        if l.words.is_empty() {
            out += &sung(l);
        }
        for (j, w) in l.words.iter().enumerate() {
            let shown = if j + 1 == l.words.len() { w.text.trim_end() } else { &w.text };
            // A tag opens each word; one right after it says it ended before the next began.
            out +=
                &format!("<{}>{}", stamp(w.from), shown.split('\n').map(str::trim_start).collect::<Vec<_>>().join(" "));
            if w.to > w.from && l.words.get(j + 1).is_none_or(|n| n.from - w.to >= 60) {
                let space = out.ends_with(' ');
                out.truncate(out.trim_end().len());
                out += &format!("<{}>{}", stamp(w.to), if space { " " } else { "" });
            }
        }
        out.push('\n');
        // A long rest gets an empty line, so the last one isn't lit all through it.
        if let (Some(end), Some(next)) = (end, timed.get(i + 1))
            && next.0 - end >= 4000
        {
            out += &format!("[{}]\n", stamp(*end));
        }
    }
    Some((plain, out.trim_end().to_owned()))
}

// ---- Line by line, and plain ----

async fn lrclib(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let v = get_json(http, "https://lrclib.net/api/search", &[("track_name", &w.title), ("artist_name", &w.artist)])
        .await?;
    Some(v.and_then(|v| from_lrclib(v.as_array()?, w)))
}

/// Timed lyrics of a recording as long as this one, else plain ones.
fn from_lrclib(found: &[Value], w: &Wanted) -> Option<Lyrics> {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().trim().to_owned();
    let long = |v: &Value| v["duration"].as_f64();
    let mut same: Vec<&Value> = found
        .iter()
        .enumerate()
        .filter(|(i, v)| {
            w.is(
                v["trackName"].as_str().unwrap_or_default(),
                v["artistName"].as_str().unwrap_or_default(),
                long(v),
                *i == 0,
            )
        })
        .map(|(_, v)| v)
        .collect();
    same.sort_by(|a, b| {
        (long(a).unwrap_or(0.0) - w.seconds as f64).abs().total_cmp(&(long(b).unwrap_or(0.0) - w.seconds as f64).abs())
    });
    let timed = same.iter().find(|v| w.times_fit(long(v), 4.0) && !text(v, "syncedLyrics").is_empty());
    timed
        .map(|v| (text(v, "plainLyrics"), text(v, "syncedLyrics")))
        .or_else(|| same.iter().map(|v| text(v, "plainLyrics")).find(|t| !t.is_empty()).map(|t| (t, String::new())))
}

async fn kugou(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let words = format!("{} - {}", w.title, w.artist);
    let q = [("version", "9108"), ("plat", "0"), ("pagesize", "8"), ("showtype", "0"), ("keyword", words.as_str())];
    let found = get_json(http, "https://mobileservice.kugou.com/api/v3/search/song", &q).await??;
    let mut songs: Vec<(f64, &str)> = found["data"]["info"]
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let long = s["duration"].as_f64();
            let ok = w.is(s["songname"].as_str()?, s["singername"].as_str()?, long, i == 0) && w.times_fit(long, 4.0);
            if !ok {
                return None;
            }
            Some(((long.unwrap_or(0.0) - w.seconds as f64).abs(), s["hash"].as_str()?))
        })
        .collect();
    songs.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, hash) in songs.into_iter().take(3) {
        let c = get_json(
            http,
            "https://lyrics.kugou.com/search",
            &[("ver", "1"), ("man", "yes"), ("client", "pc"), ("hash", hash)],
        )
        .await??;
        let Some(c) = c["candidates"].as_array().and_then(|c| c.first()) else { continue };
        let id = c["id"].as_str().map_or_else(|| c["id"].to_string(), str::to_owned);
        let key = c["accesskey"].as_str().unwrap_or_default();
        let q = [
            ("fmt", "lrc"),
            ("charset", "utf8"),
            ("client", "pc"),
            ("ver", "1"),
            ("id", id.as_str()),
            ("accesskey", key),
        ];
        let file = get_json(http, "https://lyrics.kugou.com/download", &q).await??;
        let lrc = String::from_utf8(STANDARD.decode(file["content"].as_str()?).ok()?).ok()?;
        let lrc = without_credits(&lrc);
        return Some((!lrc.is_empty()).then(|| (String::new(), lrc)));
    }
    Some(None)
}

/// KuGou's files open and close with who made the song, as lines of it.
fn without_credits(lrc: &str) -> String {
    let lines: Vec<&str> = lrc
        .lines()
        .map(str::trim)
        .filter(|l| l.strip_prefix('[').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())))
        .collect();
    let credit = |l: &&str| l.split_once(']').is_some_and(|(_, t)| t.contains([':', '：']));
    let from = lines[..lines.len().min(60) / 2].iter().rposition(credit).map_or(0, |i| i + 1);
    let rest = &lines[from..];
    let tail = rest.len().saturating_sub(30);
    let to = rest[tail..].iter().position(credit).map_or(rest.len(), |i| tail + i);
    rest[..to].join("\n")
}

async fn youtube_music(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    let video = match &w.video {
        Some(v) => v.clone(),
        None => {
            let found = youtube::look_up(http, &format!("{} {}", w.artist, w.title)).await.ok()?;
            let hit = found
                .into_iter()
                .enumerate()
                .find(|(i, s)| w.is(&s.title, &s.artist, Some(s.duration as f64), *i == 0));
            let Some((_, s)) = hit else { return Some(None) };
            s.key
        }
    };
    Some(youtube::lyrics(http, &video).await.ok()?.map(|t| (t, String::new())))
}

async fn lyrics_ovh(http: &reqwest::Client, w: &Wanted) -> Option<Option<Lyrics>> {
    if w.artist.is_empty() {
        return Some(None);
    }
    let mut url = reqwest::Url::parse("https://api.lyrics.ovh/v1").ok()?;
    url.path_segments_mut().ok()?.push(&w.artist).push(&w.title);
    let v = get_json(http, url.as_str(), &[]).await?;
    Some(v.and_then(|v| {
        Some(v["lyrics"].as_str()?.trim().to_owned()).filter(|t| !t.is_empty()).map(|t| (t, String::new()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wanted(title: &str, artist: &str, seconds: i64) -> Wanted {
        Wanted { title: title.into(), artist: artist.into(), seconds, video: None }
    }

    #[test]
    fn reads_ttml() {
        let t = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><head><metadata><p begin="1">no</p></metadata></head><body><div>
            <p begin="5.1" end="7.0"><span begin="5.1" end="5.4">Red</span> <span begin="5.4" end="5.6">bal</span><span begin="5.6" end="6.0">loon</span><span ttm:role="x-bg"><span begin="6.5" end="7">(oh)</span></span></p>
            <p begin="1:12.000" end="1:13">plain line</p></div></body></tt>"#;
        let (plain, timed) = from_ttml(t).unwrap();
        assert_eq!(plain, "Red balloon (oh)\nplain line");
        assert_eq!(
            timed,
            "[00:05.100]<00:05.100>Red <00:05.400>bal<00:05.600>loon<00:06.000> <00:06.500>(oh)<00:07.000>\n[00:07.000]\n[01:12.000]plain line"
        );
        let l = lyrics::parse("", &timed);
        assert_eq!((l[0].text.as_str(), l.len()), ("Red balloon (oh)", 3));
        assert_eq!(
            l[0].words.iter().map(|w| (w.text.as_str(), w.from, w.to)).collect::<Vec<_>>(),
            [("Red", 5100, 5400), ("balloon", 5400, 6000), ("(oh)", 6500, 7000)]
        );
        assert!(from_ttml("<!DOCTYPE a [<!ENTITY b 'c'>]><tt><body><p>&b;</p></body></tt>").is_none());
        assert_eq!(
            from_ttml("<tt><body><p>only</p><p>words</p></body></tt>").unwrap(),
            ("only\nwords".into(), String::new())
        );
    }

    #[test]
    fn reads_syllables() {
        let w = wanted("Kite", "Someone", 0);
        let v = json!({"metadata": {"source": "Apple"}, "lyrics": [{"time": 0, "text": "Ann B/Carl D"}, {"time": 1000, "duration": 900, "text": "up high", "syllabus": [{"time": 1000, "duration": 300, "text": "up "}, {"time": 1300, "duration": 500, "text": "high"}]}]});
        assert_eq!(from_plus(&v, &w).unwrap().1, "[00:01.000]<00:01.000>up <00:01.300>high<00:01.800>");
        assert!(
            from_plus(&json!({"metadata": {"source": "QQ Music"}, "lyrics": [{"time": 1, "text": "x"}]}), &w).is_none()
        );
        assert!(
            from_plus(
                &json!({"metadata": {"title": "Boat", "artist": "Someone"}, "lyrics": [{"time": 1, "text": "x"}]}),
                &w
            )
            .is_none()
        );
    }

    #[test]
    fn picks_the_same_recording() {
        let r = |t: &str, d: f64, s: &str| json!({"trackName": t, "artistName": "A", "duration": d, "plainLyrics": "p", "syncedLyrics": s});
        let w = wanted("Song", "A", 200);
        assert_eq!(
            from_lrclib(&[r("Song", 300.0, "[00:01.00]long"), r("Song", 201.0, "[00:01.00]x")], &w).unwrap().1,
            "[00:01.00]x"
        );
        assert_eq!(from_lrclib(&[r("Song", 300.0, "[00:01.00]long")], &w).unwrap(), ("p".into(), String::new()));
        assert!(from_lrclib(&[r("Other", 200.0, "[00:01.00]x")], &w).is_none());
        // The other script: by length, and only the first.
        assert!(
            from_lrclib(&[r("أغنية", 201.0, "[00:01.00]x")], &w).is_some()
                && from_lrclib(&[r("أغنية", 290.0, "")], &w).is_none()
        );
    }

    #[test]
    fn says_what_was_found() {
        assert_eq!(describe(&("a\nb".into(), String::new())), "Plain text, 2 lines");
        assert_eq!(describe(&(String::new(), "[00:01.00]x".into())), "Line by line, 1 line");
        assert_eq!(describe(&(String::new(), "[00:01.000]<00:01.000>x<00:02.000>".into())), "Word by word, 1 line");
    }

    #[test]
    fn tells_songs_apart() {
        assert!(same_words("red kite in the sky", Some("a red kite, the sky"), "Kite"));
        assert!(!same_words("completely other text here", Some("a red kite, the sky"), "Kite"));
        assert!(!same_words("english words", None, "تملي معاك") && same_words("كلمات كثيرة", None, "تملي معاك"));
        let t = tidy(&wanted("Someone - Kite (Official Video) ft. X.mp3", "Unknown artist", 9));
        assert_eq!((t.title.as_str(), t.artist.as_str()), ("Kite", "Someone"));
        assert_eq!(tidy(&wanted("Kite - Remastered", "Someone", 9)).title, "Kite - Remastered");
        assert_eq!(
            without_credits("[ti:x]\n[00:00.10]词：Q\n[00:02.00]one\n[00:03.00]two\n[03:00.00]OP：Z"),
            "[00:02.00]one\n[00:03.00]two"
        );
    }

    // Asks every source, and prints only how much each gave: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_sources() {
        let http = reqwest::Client::new();
        let mut timed = 0;
        for w in [
            wanted("Shape of You", "Ed Sheeran", 234),
            wanted("Blinding Lights", "The Weeknd", 200),
            wanted("تملي معاك", "عمرو دياب", 266),
        ] {
            let size = |s: Said| s.map(|l| l.map(|(p, t)| (p.lines().count(), t.lines().count(), has_words(&t))));
            let (a, b, c, d, e, f, g) = tokio::join!(
                lrc_red(&http, &w),
                better_lyrics(&http, &w),
                lyrics_plus(&http, &w),
                lrclib(&http, &w),
                kugou(&http, &w),
                youtube_music(&http, &w),
                lyrics_ovh(&http, &w)
            );
            println!(
                "{}: red {:?}, better {:?}, plus {:?}, lrclib {:?}, kugou {:?}, youtube {:?}, ovh {:?}",
                w.title,
                size(a),
                size(b),
                size(c),
                size(d),
                size(e),
                size(f),
                size(g)
            );
            let t = std::time::Instant::now();
            let Ok(Some(l)) = find(&http, &w, [true; 7]).await else {
                println!("  none, {:?}", t.elapsed());
                continue;
            };
            println!("  chosen: words {}, {:?}", has_words(&l.1), t.elapsed());
            timed += has_words(&l.1) as u32;
        }
        assert!(timed >= 2);
    }
}
