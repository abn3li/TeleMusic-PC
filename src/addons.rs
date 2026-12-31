//! Addons: servers other people run, added by link, that can offer lossless copies of songs and
//! lyrics. The same plain GETs with JSON answers as the phone app. Nothing an addon says is
//! trusted: every field is capped, links are checked, and what comes back is only ever played or shown.
use crate::db::{Song, Source, fold};
use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const MANIFEST_LIMIT: usize = 256 << 10;
const REPLY_LIMIT: usize = 3 << 20;
/// Looking for one song, all addons together.
const FIND_TIME: Duration = Duration::from_secs(45);
const MISS_TIME: Duration = Duration::from_secs(3600);
/// After an addon didn't answer, so the song isn't known to be missing.
const TROUBLE_TIME: Duration = Duration::from_secs(120);
const LINK_TIME: Duration = Duration::from_secs(1800);
const PAUSE: Duration = Duration::from_secs(180);
const PAUSE_AFTER: u32 = 4;
/// Seconds two copies of one recording may differ by.
pub const SLACK: i64 = 3;
/// A video may be this much longer or shorter than the album's copy. Then they're compared by ear.
const VIDEO_SLACK: i64 = 25;

// ---- What an addon says about itself ----

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    /// select, toggle, text, number or password.
    pub kind: String,
    pub label: String,
    pub help: String,
    pub default: Option<String>,
    /// Value and label.
    pub options: Vec<(String, String)>,
    pub placeholder: String,
}

impl Field {
    /// A value to keep out of sight.
    pub fn secret(&self) -> bool {
        let named = |s: &str| {
            let low = s.to_lowercase();
            ["key", "token", "secret", "pass", "pwd", "cookie", "session", "credential", "bearer"]
                .iter()
                .any(|w| low.contains(w))
                || low.contains("auth") && !low.contains("author")
                || low.split(|c: char| !c.is_alphabetic()).any(|w| w == "arl")
                || s.contains("Arl")
        };
        self.kind == "password" || named(&self.key) || named(&self.label)
    }
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub about: String,
    resources: Vec<String>,
    pub fields: Vec<Field>,
    raw: Value,
}

/// A text field, trimmed and capped; numbers count as text.
fn text(v: &Value, key: &str, max: usize) -> Option<String> {
    let t = plain_value(&v[key])?;
    let t: String = t.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect();
    (!t.is_empty()).then_some(t)
}

fn plain_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn items<'a>(v: &'a Value, key: &str, max: usize) -> impl Iterator<Item = &'a Value> + use<'a> {
    v[key].as_array().into_iter().flatten().take(max)
}

impl Manifest {
    fn read(v: &Value) -> Option<Self> {
        let field = |f: &Value| {
            let key = text(f, "key", 60)?;
            Some(Field {
                kind: text(f, "type", 20).map_or("text".into(), |t| t.to_lowercase()),
                label: text(f, "label", 80).unwrap_or_else(|| key.clone()),
                help: text(f, "help", 200).unwrap_or_default(),
                default: text(f, "default", 500),
                options: items(f, "options", 100)
                    .filter_map(|o| {
                        let value = text(o, "value", 200)?;
                        Some((value.clone(), text(o, "label", 80).unwrap_or(value)))
                    })
                    .collect(),
                placeholder: text(f, "placeholder", 80).unwrap_or_default(),
                key,
            })
        };
        Some(Self {
            id: text(v, "id", 120)?,
            name: text(v, "name", 60)?,
            version: text(v, "version", 30).unwrap_or("0".into()),
            about: text(v, "description", 300).unwrap_or_default(),
            resources: items(v, "resources", 100).filter_map(|r| Some(r.as_str()?.trim().to_lowercase())).collect(),
            fields: items(v, "settings", 30).filter_map(field).collect(),
            raw: v.clone(),
        })
    }

    fn can(&self, what: &str) -> bool {
        self.resources.iter().any(|r| r == what)
    }
    fn by_isrc(&self) -> bool {
        self.can("isrc") || self.can("resolve-isrc")
    }
    pub fn copies(&self) -> bool {
        self.by_isrc() || self.can("resolve") || self.can("search")
    }
    pub fn lyrics(&self) -> bool {
        self.can("lyrics")
    }
    /// What it does here, in words.
    pub fn gives(&self) -> String {
        match (self.copies(), self.lyrics()) {
            (true, true) => "Better quality, lyrics",
            (true, false) => "Better quality",
            (false, true) => "Lyrics",
            _ => "Nothing this app uses",
        }
        .into()
    }
}

#[derive(Clone, Debug)]
pub struct Addon {
    pub base: String,
    pub manifest: Manifest,
    pub on: bool,
    pub settings: BTreeMap<String, String>,
}

impl Addon {
    /// Where it lives. The rest of the link can hold a key, so it's never shown.
    pub fn host(&self) -> String {
        Url::parse(&self.base).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
    }
    pub fn at_home(&self) -> bool {
        home_address(&self.host())
    }
    /// Out on the internet with nothing keeping its answers and keys private on the way.
    pub fn exposed(&self) -> bool {
        self.base.starts_with("http://") && !self.at_home()
    }
    pub fn value(&self, f: &Field) -> Option<String> {
        self.settings.get(&f.key).cloned().or_else(|| f.default.clone())
    }
    /// Settings that ask for plain lossless, where the ones chosen may bring something else, such as
    /// surround sound that isn't lossless. Empty when there's nothing to change.
    fn plain_lossless(&self) -> Vec<(String, String)> {
        let has = |s: &str, words: &[&str]| words.iter().any(|w| s.contains(w));
        let better = self.manifest.fields.iter().filter_map(|f| {
            let name = format!("{} {}", f.key, f.label).to_lowercase();
            if f.kind == "toggle" && has(&name, &["atmos", "dolby", "spatial", "360"]) {
                return Some(pair(&f.key, "false"));
            }
            let said = |o: &(String, String)| format!("{} {}", o.0, o.1).to_lowercase();
            let lossless =
                f.options.iter().filter(|o| has(&said(o), &["lossless", "flac"]) && !said(o).contains("lossy"));
            // CD quality is there more often than anything above it.
            let pick = lossless.max_by_key(|o| has(&said(o), &["16-bit", "16 bit", "16bit", "44.1", "cd "]))?;
            Some(pair(&f.key, &pick.0))
        });
        better.filter(|(k, v)| self.options().iter().all(|o| o.0 != *k || o.1 != *v)).collect()
    }

    fn options(&self) -> Vec<(String, String)> {
        self.manifest.fields.iter().filter_map(|f| Some((f.key.clone(), self.value(f)?))).collect()
    }
}

/// An address that only means something on this network, judged by its text.
pub fn home_address(host: &str) -> bool {
    let h = host.to_lowercase();
    let h = h.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        let v4 = |ip: std::net::Ipv4Addr| {
            let o = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || o[0] == 0
                || o[0] == 100 && (64..128).contains(&o[1])
        };
        return match ip {
            std::net::IpAddr::V4(ip) => v4(ip),
            std::net::IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
                    || ip.to_ipv4_mapped().is_some_and(v4)
            }
        };
    }
    !h.is_empty()
        && (!h.contains('.')
            || [".localhost", ".local", ".lan", ".home", ".internal", ".home.arpa"].iter().any(|e| h.ends_with(e)))
}

// ---- Asking ----

#[derive(Debug)]
struct Fail {
    why: &'static str,
    unreachable: bool,
}

const fn fail(why: &'static str) -> Fail {
    Fail { why, unreachable: false }
}

/// A GET that follows redirects itself: https never drops to http, and an addon out on the
/// internet can't send this PC to a device at home. Errors never hold the link.
async fn fetch(
    http: &reqwest::Client,
    url: &Url,
    home: bool,
    range: Option<(u64, u64)>,
    time: Duration,
) -> Result<reqwest::Response, Fail> {
    let mut url = url.clone();
    for _ in 0..6 {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(fail("The addon sent a link that isn't a web link."));
        }
        if !home && home_address(url.host_str().unwrap_or_default()) {
            return Err(fail("The addon sent a link to a home address."));
        }
        let mut ask = http.get(url.clone()).timeout(time);
        if let Some((a, b)) = range {
            ask = ask.header("Range", format!("bytes={a}-{b}"));
        }
        let answer = ask.send().await.map_err(|e| {
            if e.is_timeout() && !e.is_connect() {
                fail("The addon took too long to answer.")
            } else {
                Fail { why: "The addon didn't answer.", unreachable: true }
            }
        })?;
        if !matches!(answer.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(answer);
        }
        let next = answer
            .headers()
            .get("location")
            .and_then(|l| url.join(l.to_str().ok()?).ok())
            .ok_or(fail("The addon's link leads nowhere."))?;
        if url.scheme() == "https" && next.scheme() != "https" {
            return Err(fail("The addon's secure link leads to an open one."));
        }
        url = next;
    }
    Err(fail("The addon's link goes round in circles."))
}

struct Reply {
    status: StatusCode,
    json: Value,
    retry: u64,
    url: Url,
}

async fn get(http: &reqwest::Client, url: &Url, home: bool, limit: usize) -> Result<Reply, Fail> {
    let mut r = fetch(http, url, home, None, Duration::from_secs(30)).await?;
    let retry = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse().ok()).unwrap_or(5);
    let (status, url) = (r.status(), r.url().clone());
    let mut body = vec![];
    while let Some(part) = r.chunk().await.map_err(|_| fail("The addon's answer broke off."))? {
        body.extend_from_slice(&part);
        if body.len() > limit {
            return Err(fail("The addon's answer is too big."));
        }
    }
    let json = serde_json::from_slice::<Value>(&body).ok().filter(Value::is_object).unwrap_or(Value::Null);
    Ok(Reply { status, json, retry, url })
}

/// The addon's own link: no /manifest.json, slash or fragment at the end. Its query stays.
fn base_of(link: &str) -> Option<String> {
    let mut url = Url::parse(link.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())?;
    url.set_fragment(None);
    let mut parts: Vec<String> = url.path_segments()?.filter(|s| !s.is_empty()).map(str::to_owned).collect();
    if parts.last().is_some_and(|p| p.eq_ignore_ascii_case("manifest.json")) {
        parts.pop();
    }
    url.set_path(&parts.join("/"));
    Some(url.into())
}

fn endpoint(base: &str, path: &[&str], query: &[(String, String)]) -> Option<Url> {
    let mut url = Url::parse(base).ok()?;
    url.path_segments_mut().ok()?.pop_if_empty().extend(path);
    let kept: Vec<(String, String)> =
        url.query_pairs().into_owned().filter(|(k, _)| query.iter().all(|q| q.0 != *k)).collect();
    url.set_query(None);
    if !kept.is_empty() || !query.is_empty() {
        url.query_pairs_mut().extend_pairs(kept).extend_pairs(query);
    }
    Some(url)
}

fn pair(k: &str, v: impl Into<String>) -> (String, String) {
    (k.to_owned(), v.into())
}

// ---- The same recording ----

/// Lower case, no accents, letters and digits only.
fn plain(t: &str) -> String {
    let bare: String = t.nfd().filter(|c| !is_combining_mark(*c)).collect();
    let spaced: String = fold(&bare).chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn artists(names: &str) -> HashSet<String> {
    let mut parts = vec![String::new()];
    for word in names.replace([',', '&', ';', '/'], " , ").split_whitespace() {
        if matches!(word.to_lowercase().as_str(), "," | "and" | "x" | "with" | "feat" | "feat." | "ft" | "ft.") {
            parts.push(String::new());
        } else {
            *parts.last_mut().unwrap() += &format!("{word} ");
        }
    }
    let bare = |p: &String| plain(p).trim_start_matches("the ").to_owned();
    parts.iter().map(bare).filter(|p| !p.is_empty()).collect()
}

/// The title itself, and the words around it that make it another recording.
fn title_parts(title: &str, by: &HashSet<String>) -> (String, HashSet<String>) {
    const VERSIONS: [&str; 22] = [
        "live",
        "remix",
        "remixed",
        "mix",
        "acoustic",
        "unplugged",
        "instrumental",
        "karaoke",
        "cappella",
        "acapella",
        "demo",
        "edit",
        "version",
        "cover",
        "sped",
        "slowed",
        "reverb",
        "nightcore",
        "lofi",
        "orchestral",
        "extended",
        "remake",
    ];
    let (mut core, mut extra, mut depth) = (String::new(), String::new(), 0);
    for c in title.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth > 0 => {
                depth -= 1;
                extra.push(' ');
            }
            c if depth > 0 => extra.push(c),
            c => core.push(c),
        }
    }
    // "Artist - Title", as videos are named.
    if let Some((first, rest)) = core.split_once(" - ")
        && !by.is_empty()
        && artists(first).iter().any(|a| by.contains(a))
    {
        core = rest.to_owned();
    }
    if let Some((first, rest)) = core.clone().split_once(" - ") {
        core = first.to_owned();
        extra += &format!(" {rest}");
    }
    let name = plain(&core);
    let extra = plain(&extra).split(' ').filter(|w| VERSIONS.contains(w)).map(str::to_owned).collect();
    (if name.is_empty() { plain(title) } else { name }, extra)
}

pub fn same_song(title: &str, artist: &str, other_title: &str, other_artist: &str) -> bool {
    let (a, b) = (artists(artist), artists(other_artist));
    let all = &a | &b;
    title_parts(title, &all) == title_parts(other_title, &all) && !a.is_disjoint(&b)
}

pub fn valid_isrc(code: &str) -> Option<String> {
    let c = code.trim().to_uppercase();
    let b = c.as_bytes();
    (b.len() == 12
        && b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..5].iter().all(u8::is_ascii_alphanumeric)
        && b[5..].iter().all(u8::is_ascii_digit))
    .then_some(c)
}

/// What a video by someone else may hold, by its name: "Artist - Title (Lyrics)", or the other way round.
pub fn uploaded(song: &Song) -> Vec<(String, String)> {
    let title = song.title.replace(['–', '—', '|'], "-");
    let Some((a, b)) = title.split_once("- ").or_else(|| title.split_once(" -")) else { return vec![] };
    let bare = |s: &str| {
        let mut words: Vec<&str> = s.split_whitespace().collect();
        let noise = ["lyrics", "lyric", "with", "official", "video", "audio", "music", "hd", "hq", "4k"];
        while words.len() > 1 && words.last().is_some_and(|w| noise.contains(&w.to_lowercase().as_str())) {
            words.pop();
        }
        words.join(" ")
    };
    let (a, b) = (bare(a), bare(b));
    if a.is_empty() || b.is_empty() { vec![] } else { vec![(b.clone(), a.clone()), (a, b)] }
}

/// The recording's worldwide code, from Deezer's open catalogue.
async fn isrc_of(http: &reqwest::Client, song: &Song) -> Option<String> {
    let words = format!(
        "{} {}",
        song.artist.split([',', '&', ';']).next().unwrap_or_default().trim(),
        crate::lyrics::clean(&song.title)
    );
    let url = endpoint("https://api.deezer.com", &["search"], &[pair("q", words), pair("limit", "10")])?;
    let found =
        tokio::time::timeout(Duration::from_secs(6), get(http, &url, false, REPLY_LIMIT)).await.ok()?.ok()?.json;
    items(&found, "data", 10).find_map(|t| {
        let near = song.duration == 0 || (t["duration"].as_i64()? - song.duration).abs() <= SLACK;
        let same = same_song(&song.title, &song.artist, t["title"].as_str()?, t["artist"]["name"].as_str()?);
        (near && same).then(|| valid_isrc(t["isrc"].as_str()?)).flatten()
    })
}

struct Track {
    id: String,
    title: String,
    artist: String,
    seconds: i64,
    isrc: Option<String>,
    url: Option<String>,
    format: String,
    unsure: bool,
}

impl Track {
    fn read(v: &Value) -> Option<Self> {
        let number = |k: &str| v[k].as_f64().or_else(|| v[k].as_str()?.parse().ok());
        Some(Self {
            id: text(v, "id", 500).or_else(|| text(v, "trackId", 500))?,
            title: text(v, "title", 300).or_else(|| text(v, "name", 300)).unwrap_or_default(),
            artist: text(v, "artist", 300).or_else(|| text(v, "artistName", 300)).unwrap_or_default(),
            seconds: number("duration").or_else(|| Some(number("durationMs")? / 1000.0)).unwrap_or(0.0) as i64,
            isrc: text(v, "isrc", 20).and_then(|c| valid_isrc(&c)),
            url: text(v, "streamURL", 4000).or_else(|| text(v, "url", 4000)),
            format: text(v, "format", 20).unwrap_or_default().to_lowercase(),
            unsure: false,
        })
    }

    /// The track, if it's the song or may be.
    fn matching(mut self, song: &Song, isrc: Option<&str>) -> Option<Self> {
        let coded = isrc.zip(self.isrc.as_deref()).map(|(a, b)| a == b);
        if coded == Some(true) {
            return Some(self);
        }
        let known = song.duration > 0 && self.seconds > 0;
        let apart = if known { (song.duration - self.seconds).abs() } else { 0 };
        let named = same_song(&song.title, &song.artist, &self.title, &self.artist);
        if named && apart <= SLACK && coded.is_none() {
            return Some(self);
        }
        self.unsure = true;
        let named = named || uploaded(song).iter().any(|(t, a)| same_song(t, a, &self.title, &self.artist));
        (named && known && apart <= VIDEO_SLACK).then_some(self)
    }
}

// ---- A copy to play ----

/// Another copy of a song, checked to be there, lossless and possible to seek in.
#[derive(Clone, Debug)]
pub struct Copy {
    http: reqwest::Client,
    url: Url,
    home: bool,
    pub size: u64,
    pub ext: &'static str,
    /// The addon's name.
    pub from: String,
    pub detail: String,
    /// Only its name fits: it has to sound the same, and may stand at another moment.
    pub unsure: bool,
    until: Instant,
}

impl Copy {
    /// The file from `start` to its end, to be read as it comes. Each request takes these servers
    /// most of a second to begin, so asking for piece after piece would be slow.
    pub async fn from(&self, start: u64) -> Result<reqwest::Response> {
        let all = fetch(&self.http, &self.url, self.home, Some((start, self.size - 1)), Duration::from_secs(3600));
        let answer = tokio::time::timeout(Duration::from_secs(30), all)
            .await
            .context("The addon took too long to answer.")?
            .map_err(|f| anyhow::anyhow!(f.why))?;
        if answer.status() != 206 {
            bail!("The addon refused the file ({})", answer.status().as_u16());
        }
        let begins = answer.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or_default();
        if !begins.trim_start_matches("bytes").trim().starts_with(&format!("{start}-")) {
            bail!("The addon sent another part of the file");
        }
        Ok(answer)
    }
}

async fn read_up_to(mut answer: reqwest::Response, max: usize) -> Option<Vec<u8>> {
    let mut out = vec![];
    while let Some(part) = answer.chunk().await.ok()? {
        out.extend_from_slice(&part);
        if out.len() > max {
            return None;
        }
    }
    Some(out)
}

/// By the file's own first bytes, whatever the addon calls it. An MP4 says only that much, so
/// there the addon's word is needed.
fn lossless_kind(head: &[u8], said: &str) -> Option<&'static str> {
    match head {
        [b'f', b'L', b'a', b'C', ..] => Some("flac"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some("wav"),
        [b'F', b'O', b'R', b'M', ..] => Some("aiff"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] if said.contains("alac") => Some("m4a"),
        _ => None,
    }
}

/// Whether a kept file came from an addon.
pub fn is_copy(path: &str) -> bool {
    Path::new(path).file_stem().is_some_and(|s| s.to_string_lossy().ends_with(".addon"))
}

#[derive(Default)]
struct Live {
    copies: HashMap<i64, Copy>,
    misses: HashMap<i64, Instant>,
    looking: HashSet<i64>,
    /// Failures in a row, and until when it's left alone.
    trouble: HashMap<String, (u32, Option<Instant>)>,
    notes: HashMap<String, String>,
}

/// Everything needed to ask, apart from the window's thread.
#[derive(Clone)]
pub struct Asker {
    http: reqwest::Client,
    live: Arc<Mutex<Live>>,
    list: Vec<Addon>,
}

impl Asker {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap()
    }

    fn paused(&self, id: &str) -> bool {
        self.live().trouble.get(id).and_then(|t| t.1).is_some_and(|u| u > Instant::now())
    }

    fn worked(&self, addon: &Addon, ok: bool, weight: u32) {
        let mut live = self.live();
        if ok {
            live.trouble.remove(&addon.manifest.id);
            return;
        }
        let t = live.trouble.entry(addon.manifest.id.clone()).or_default();
        t.0 += weight;
        if t.0 >= PAUSE_AFTER * 2 {
            *t = (0, Some(Instant::now() + PAUSE));
        }
    }

    /// Err when it couldn't be asked; Ok(None) when it answered that it has nothing.
    async fn ask(
        &self,
        addon: &Addon,
        path: &[&str],
        query: Vec<(String, String)>,
        with_settings: bool,
    ) -> Result<Option<Value>, ()> {
        if self.paused(&addon.manifest.id) {
            return Err(());
        }
        let mut all = if with_settings { addon.options() } else { vec![] };
        all.retain(|(k, _)| query.iter().all(|q| q.0 != *k));
        all.extend(query);
        let url = endpoint(&addon.base, path, &all).ok_or(())?;
        for turn in 0..4 {
            match get(&self.http, &url, addon.at_home(), REPLY_LIMIT).await {
                Err(f) => {
                    self.worked(addon, false, if f.unreachable { 2 } else { 1 });
                    return Err(());
                }
                Ok(r) => {
                    if let Some(note) = text(&r.json["notice"], "message", 120) {
                        self.live().notes.insert(addon.manifest.id.clone(), note);
                    }
                    if r.status.is_success() {
                        self.worked(addon, true, 0);
                        return Ok(r.json.is_object().then_some(r.json));
                    }
                    // Still getting the file ready: it says when to come back.
                    if r.status == 503 && path[0] == "stream" && turn < 3 {
                        tokio::time::sleep(Duration::from_secs(r.retry.clamp(1, 30))).await;
                        continue;
                    }
                    let busy = r.status == 429 || r.status.is_server_error();
                    self.worked(addon, !busy, 1);
                    return if busy { Err(()) } else { Ok(None) };
                }
            }
        }
        Err(())
    }

    /// The song in the addon's catalogue, apart from the ones `tried` already.
    async fn track(
        &self,
        addon: &Addon,
        song: &Song,
        isrc: Option<&str>,
        tried: &[String],
    ) -> Result<Option<Track>, ()> {
        let m = &addon.manifest;
        let new = |t: &Track| !tried.contains(&t.id);
        let mut trouble = false;
        if let (Some(code), true) = (isrc, m.by_isrc()) {
            match self.ask(addon, &["resolve-isrc"], vec![pair("isrc", code)], true).await {
                Ok(Some(v)) => {
                    let raw = [&v["track"], &v["tracks"][0], &v["item"], &v].into_iter().find(|x| x.is_object());
                    // Asked for by its code: without one of its own, that is what it is.
                    if let Some(t) =
                        raw.and_then(Track::read).filter(|t| new(t) && t.isrc.as_deref().is_none_or(|c| c == code))
                    {
                        return Ok(Some(t));
                    }
                }
                Ok(None) => {}
                Err(()) => trouble = true,
            }
        }
        if m.can("resolve") {
            let mut q = vec![pair("title", &song.title), pair("artist", &song.artist)];
            q.extend(isrc.map(|c| pair("isrc", c)));
            if song.duration > 0 {
                q.push(pair("durationMs", (song.duration * 1000).to_string()));
            }
            match self.ask(addon, &["resolve"], q, true).await {
                // It answered: its word stands.
                Ok(Some(v)) if tried.is_empty() => {
                    let raw = [&v["item"], &v["track"], &v].into_iter().find(|x| x.is_object());
                    return Ok(raw.and_then(Track::read).and_then(|t| t.matching(song, isrc)));
                }
                Ok(_) => {}
                Err(()) => trouble = true,
            }
        }
        if m.can("search") {
            let first = song.artist.split([',', '&', ';']).next().unwrap_or_default().trim();
            let mut words = vec![
                format!("{first} {}", crate::lyrics::clean(&song.title)),
                format!("{} {}", song.artist, song.title),
            ];
            // As its title says, whoever uploaded it.
            words.extend(uploaded(song).first().map(|(t, a)| format!("{a} {}", crate::lyrics::clean(t))));
            words.dedup();
            let mut maybe: Vec<Track> = vec![];
            for q in words {
                match self.ask(addon, &["search"], vec![pair("q", q), pair("limit", "10")], true).await {
                    Ok(Some(v)) => {
                        let fits = |t: Track| t.matching(song, isrc).filter(new);
                        for t in items(&v, "tracks", 50).filter_map(Track::read).filter_map(fits) {
                            if !t.unsure {
                                return Ok(Some(t));
                            }
                            maybe.push(t);
                        }
                    }
                    Ok(None) => {}
                    Err(()) => trouble = true,
                }
            }
            if let Some(t) = maybe.into_iter().min_by_key(|t| (t.seconds - song.duration).abs()) {
                return Ok(Some(t));
            }
        }
        if trouble { Err(()) } else { Ok(None) }
    }

    async fn copy(&self, addon: &Addon, track: Track) -> Result<Option<Copy>, ()> {
        let found = self.copy_as(addon, &track, vec![]).await?;
        let plain = addon.plain_lossless();
        if found.is_some() || track.url.is_some() || plain.is_empty() {
            return Ok(found);
        }
        self.copy_as(addon, &track, plain).await
    }

    async fn copy_as(&self, addon: &Addon, track: &Track, settings: Vec<(String, String)>) -> Result<Option<Copy>, ()> {
        let (link, said, detail, expires) = match track.url.clone() {
            Some(u) => (u, track.format.clone(), String::new(), None),
            None => {
                let Some(v) = self.ask(addon, &["stream", &track.id], settings, true).await? else { return Ok(None) };
                if v["encrypted"].as_bool() == Some(true) {
                    return Ok(None);
                }
                let Some(url) = text(&v, "url", 4000).or_else(|| text(&v, "streamURL", 4000)) else { return Ok(None) };
                let said = [text(&v, "format", 20), text(&v, "codec", 20)]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                let detail = match (v["bitDepth"].as_i64(), v["sampleRate"].as_f64()) {
                    (Some(b @ 1..=64), Some(r)) if (1000.0..1e6).contains(&r) => format!("{b}-bit, {} kHz", r / 1000.0),
                    _ => String::new(),
                };
                let expires = v["expiresAt"].as_f64().map(|t| if t < 1e10 { t * 1000.0 } else { t });
                (url, said, detail, expires)
            }
        };
        let Ok(url) = Url::parse(&link) else { return Ok(None) };
        let left = expires.map_or(LINK_TIME, |ms| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as f64;
            Duration::from_millis((ms - now - 60_000.0).clamp(0.0, 86_400_000.0) as u64)
        });
        let answer =
            fetch(&self.http, &url, addon.at_home(), Some((0, 15)), Duration::from_secs(30)).await.map_err(|_| ())?;
        // Without ranges it can't be played while it arrives.
        let size = answer
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse::<u64>().ok());
        let (true, Some(size @ 1..=0x8000_0000)) = (answer.status() == 206, size) else { return Ok(None) };
        let Some(ext) = read_up_to(answer, 16).await.and_then(|head| lossless_kind(&head, &said)) else {
            return Ok(None);
        };
        let detail = [if ext == "m4a" { "ALAC".into() } else { ext.to_uppercase() }, detail]
            .into_iter()
            .filter(|d| !d.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Some(Copy {
            http: self.http.clone(),
            url,
            home: addon.at_home(),
            size,
            ext,
            from: addon.manifest.name.clone(),
            detail,
            unsure: track.unsure,
            until: Instant::now() + left,
        }))
    }

    async fn find(&self, song: &Song) -> Result<Option<Copy>, ()> {
        let list: Vec<&Addon> = self.list.iter().filter(|a| a.manifest.copies()).collect();
        let coded = list.iter().any(|a| a.manifest.by_isrc() || a.manifest.can("resolve"));
        let isrc = if coded { isrc_of(&self.http, song).await } else { None };
        let mut trouble = false;
        for addon in list {
            // The same recording can be there more than once, and not each time lossless.
            let mut tried = vec![];
            while tried.len() < 3 {
                let t = match self.track(addon, song, isrc.as_deref(), &tried).await {
                    Ok(Some(t)) => t,
                    Ok(None) => break,
                    Err(()) => {
                        trouble = true;
                        break;
                    }
                };
                tried.push(t.id.clone());
                match self.copy(addon, t).await {
                    Ok(Some(c)) => return Ok(Some(c)),
                    Ok(None) => {}
                    Err(()) => {
                        trouble = true;
                        break;
                    }
                }
            }
        }
        if trouble { Err(()) } else { Ok(None) }
    }

    /// Looks for the song, unless that's going on or its answer is still fresh.
    pub async fn look(&self, song: &Song) {
        {
            let mut live = self.live();
            let now = Instant::now();
            live.copies.retain(|_, c| c.until > now);
            live.misses.retain(|_, m| *m > now);
            if live.copies.contains_key(&song.id) || live.misses.contains_key(&song.id) || !live.looking.insert(song.id)
            {
                return;
            }
        }
        let found = tokio::time::timeout(FIND_TIME, self.find(song)).await.unwrap_or(Err(()));
        let mut live = self.live();
        live.looking.remove(&song.id);
        match found {
            Ok(Some(c)) => _ = live.copies.insert(song.id, c),
            Ok(None) => _ = live.misses.insert(song.id, Instant::now() + MISS_TIME),
            Err(()) => _ = live.misses.insert(song.id, Instant::now() + TROUBLE_TIME),
        }
    }

    pub fn known(&self, id: i64) -> Option<Copy> {
        self.live().copies.get(&id).filter(|c| c.until > Instant::now()).cloned()
    }

    /// Words from the addons, as (plain, synced): timed ones first.
    pub async fn lyrics(&self, title: &str, artist: &str) -> Option<(String, String)> {
        let mut words = None;
        for addon in self.list.iter().filter(|a| a.manifest.lyrics()) {
            let q = vec![pair("artist", artist), pair("title", title)];
            let Ok(Some(v)) = self.ask(addon, &["lyrics"], q, false).await else { continue };
            let Some(t) = v["lyrics"]
                .as_str()
                .map(|t| t.chars().take(200_000).collect::<String>())
                .filter(|t| !t.trim().is_empty())
            else {
                continue;
            };
            if crate::lyrics::parse("", &t).iter().any(|l| l.at.is_some()) {
                return Some((String::new(), t));
            }
            words.get_or_insert((t, String::new()));
        }
        words
    }

    /// Reads the addon behind a link, without adding it.
    pub async fn read(&self, link: &str) -> Result<Addon> {
        let base = base_of(link).context("That isn't a web link.")?;
        let url = endpoint(&base, &["manifest.json"], &[]).context("That isn't a web link.")?;
        let home = home_address(url.host_str().unwrap_or_default());
        let r = get(&self.http, &url, home, MANIFEST_LIMIT).await.map_err(|f| anyhow::anyhow!(f.why))?;
        if !r.status.is_success() || r.json.is_null() {
            bail!("There's no addon at that link.");
        }
        let manifest = Manifest::read(&r.json).context("The addon doesn't say its id or name.")?;
        // Sent on to https by its own server: kept that way, so keys never travel in the open first.
        let mut own = Url::parse(&base)?;
        if own.scheme() == "http" && r.url.scheme() == "https" && own.host_str() == r.url.host_str() {
            _ = own.set_scheme("https");
            _ = own.set_port(r.url.port());
        }
        let base = base_of(own.as_str()).context("That isn't a web link.")?;
        Ok(Addon { base, manifest, on: true, settings: BTreeMap::new() })
    }
}

// ---- The list, kept locked ----

pub struct Addons {
    file: PathBuf,
    pub list: Vec<Addon>,
    http: reqwest::Client,
    live: Arc<Mutex<Live>>,
}

impl Addons {
    pub fn open(file: PathBuf) -> Result<Self> {
        // Its own client: nothing the app sends elsewhere reaches an addon.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .user_agent("TeleMusic")
            .build()?;
        let mut me = Self { file, list: vec![], http, live: Arc::default() };
        if let Ok(kept) = std::fs::read(&me.file) {
            match unlock(&kept).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                Some(v) => {
                    me.list = v
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| {
                            Some(Addon {
                                base: a["base"].as_str()?.to_owned(),
                                manifest: Manifest::read(&a["manifest"])?,
                                on: a["on"].as_bool().unwrap_or(true),
                                settings: serde_json::from_value(a["settings"].clone()).unwrap_or_default(),
                            })
                        })
                        .collect();
                }
                // Locked by another Windows account: put aside, not overwritten.
                None => _ = std::fs::rename(&me.file, me.file.with_extension("unreadable")),
            }
        }
        Ok(me)
    }

    fn save(&self) -> Result<()> {
        let list: Vec<Value> = self
            .list
            .iter()
            .map(|a| json!({ "base": a.base, "manifest": a.manifest.raw, "on": a.on, "settings": a.settings }))
            .collect();
        let part = self.file.with_extension("tmp");
        std::fs::write(&part, lock(&serde_json::to_vec(&list)?)?)?;
        std::fs::rename(&part, &self.file)?;
        Ok(())
    }

    /// Changes the list and keeps it. What was found with the old one is forgotten.
    pub fn change(&mut self, f: impl FnOnce(&mut Vec<Addon>)) -> Result<()> {
        f(&mut self.list);
        let mut live = self.live.lock().unwrap();
        live.copies.clear();
        live.misses.clear();
        live.trouble.clear();
        drop(live);
        self.save()
    }

    pub fn asker(&self) -> Asker {
        Asker {
            http: self.http.clone(),
            live: self.live.clone(),
            list: self.list.iter().filter(|a| a.on).cloned().collect(),
        }
    }

    pub fn gives_copies(&self) -> bool {
        self.list.iter().any(|a| a.on && a.manifest.copies())
    }
    pub fn gives_lyrics(&self) -> bool {
        self.list.iter().any(|a| a.on && a.manifest.lyrics())
    }

    /// The last thing the addon had to say.
    pub fn note(&self, id: &str) -> String {
        self.live.lock().unwrap().notes.get(id).cloned().unwrap_or_default()
    }

    pub fn looking(&self, id: i64) -> bool {
        self.live.lock().unwrap().looking.contains(&id)
    }

    /// Its copy turned out wrong or wouldn't play.
    pub fn refuse(&self, id: i64) {
        let mut live = self.live.lock().unwrap();
        live.copies.remove(&id);
        live.misses.insert(id, Instant::now() + MISS_TIME);
    }
}

/// Whether the song could be better than it is: not from a file, nor lossless already.
pub fn improvable(s: &Song) -> bool {
    let kept = s
        .path
        .as_deref()
        .is_some_and(|p| !is_copy(p) && [".flac", ".wav"].iter().any(|e| p.to_lowercase().ends_with(e)));
    s.source != Source::File && !s.downloaded && !kept && !["flac", "wav", "alac"].iter().any(|k| s.mime.contains(k))
}

// Windows locks and unlocks with this account's own key, so another account or PC can't read it.
#[cfg(windows)]
mod dpapi {
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };

    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }
    type Call = unsafe extern "system" fn(
        *const Blob,
        *mut c_void,
        *const Blob,
        *mut c_void,
        *mut c_void,
        u32,
        *mut Blob,
    ) -> i32;

    #[link(name = "crypt32")]
    unsafe extern "system" {
        // The second argument is a name going in for one and out for the other; null is fine for both.
        fn CryptProtectData(
            input: *const Blob,
            name: *mut c_void,
            extra: *const Blob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: *const Blob,
            name: *mut c_void,
            extra: *const Blob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(p: *mut c_void) -> *mut c_void;
    }

    fn run(call: Call, bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
        const NO_WINDOW: u32 = 1;
        let input = Blob { len: bytes.len().try_into()?, data: bytes.as_ptr().cast_mut() };
        let mut out = Blob { len: 0, data: null_mut() };
        // SAFETY: Blob has the layout of DATA_BLOB. Windows only reads `input`, and on success
        // hands over `out`, which is copied and then freed the way it asks.
        unsafe {
            if call(&input, null_mut(), null(), null_mut(), null_mut(), NO_WINDOW, &mut out) == 0 || out.data.is_null()
            {
                anyhow::bail!("Windows couldn't lock or unlock a saved file");
            }
            let copy = std::slice::from_raw_parts(out.data, out.len as usize).to_vec();
            LocalFree(out.data.cast());
            Ok(copy)
        }
    }
    pub fn lock(b: &[u8]) -> anyhow::Result<Vec<u8>> {
        run(CryptProtectData, b)
    }
    pub fn unlock(b: &[u8]) -> anyhow::Result<Vec<u8>> {
        run(CryptUnprotectData, b)
    }
}
#[cfg(windows)]
pub use dpapi::{lock, unlock};

#[cfg(not(windows))]
pub fn lock(_: &[u8]) -> Result<Vec<u8>> {
    bail!("Keys are only kept on Windows")
}
#[cfg(not(windows))]
pub fn unlock(_: &[u8]) -> Result<Vec<u8>> {
    bail!("Keys are only kept on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn song(title: &str, artist: &str, duration: i64) -> Song {
        Song {
            id: 7,
            source: Source::YouTube,
            key: "k".into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration,
            art: String::new(),
            path: None,
            downloaded: false,
            liked: false,
            mime: String::new(),
        }
    }

    /// A small web server: `answer` gets the path with its query and the asked range, and gives
    /// the status, more headers and the body. Returns its address and what it was asked.
    async fn server(
        answer: impl Fn(&str) -> (u16, String, Vec<u8>) + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let (asked, log) = (Arc::new(Mutex::new(vec![])), Arc::new(answer));
        let out = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (log, asked) = (log.clone(), asked.clone());
                tokio::spawn(async move {
                    let mut buf = vec![];
                    while !buf.ends_with(b"\r\n\r\n") {
                        let mut b = [0; 1024];
                        match s.read(&mut b).await {
                            Ok(n) if n > 0 => buf.extend_from_slice(&b[..n]),
                            _ => return,
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).into_owned();
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    let (mut code, mut more, mut body) = log(&path);
                    asked.lock().unwrap().push(path);
                    let range =
                        head.lines().find_map(|l| l.to_lowercase().strip_prefix("range: bytes=").map(str::to_owned));
                    if let (Some(r), 200) = (range, code) {
                        let (a, b) = r.split_once('-').unwrap();
                        let (a, b): (usize, usize) =
                            (a.parse().unwrap(), b.parse::<usize>().unwrap().min(body.len() - 1));
                        more += &format!("Content-Range: bytes {a}-{b}/{}\r\n", body.len());
                        (code, body) = (206, body[a..=b].to_vec());
                    }
                    let top = format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n{more}\r\n",
                        body.len()
                    );
                    _ = s.write_all(&[top.as_bytes(), &body].concat()).await;
                });
            }
        });
        (at, out)
    }

    fn say(v: Value) -> (u16, String, Vec<u8>) {
        (200, String::new(), v.to_string().into_bytes())
    }

    fn asker(list: Vec<Addon>) -> Asker {
        Asker {
            http: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap(),
            live: Arc::default(),
            list,
        }
    }

    #[test]
    fn links_and_requests_are_put_together_right() {
        assert_eq!(base_of(" https://a.b/key/manifest.json?x=1#y ").unwrap(), "https://a.b/key?x=1");
        assert_eq!(
            endpoint("https://a.b/key?x=1&q=old", &["stream", "a/b c"], &[pair("q", "é&")]).unwrap().as_str(),
            "https://a.b/key/stream/a%2Fb%20c?x=1&q=%C3%A9%26"
        );
        assert_eq!(endpoint(&base_of("http://a.b").unwrap(), &["search"], &[]).unwrap().as_str(), "http://a.b/search");
        for bad in ["ftp://a.b", "file:///c:/x", "hello", ""] {
            assert!(base_of(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn home_addresses() {
        for h in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "172.20.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "[::1]",
            "[fe80::1]",
            "[fd00::1]",
            "[::ffff:192.168.1.1]",
            "router",
            "nas.local",
            "x.lan.",
        ] {
            assert!(home_address(h), "{h}");
        }
        for h in ["example.com", "8.8.8.8", "172.32.0.1", "[2606:4700::1111]", ""] {
            assert!(!home_address(h), "{h}");
        }
    }

    #[test]
    fn another_length_or_uploader_is_only_a_maybe() {
        let track = |title: &str, artist: &str, seconds: i64| {
            Track::read(&json!({ "id": "1", "title": title, "artist": artist, "duration": seconds })).unwrap()
        };
        let fits = |s: &Song, t: Track| t.matching(s, None).map(|t| !t.unsure);
        let toxicity = song("Toxicity", "System Of A Down", 225);
        assert_eq!(fits(&toxicity, track("Toxicity", "System of a Down", 224)), Some(true));
        assert_eq!(fits(&toxicity, track("Toxicity", "System of a Down", 219)), Some(false));
        assert_eq!(fits(&toxicity, track("Toxicity", "System of a Down", 190)), None);
        assert_eq!(fits(&toxicity, track("Aerials", "System of a Down", 225)), None);
        let wild = || track("Born To Be Wild", "Steppenwolf", 211);
        assert_eq!(fits(&song("Steppenwolf - Born To Be Wild", "Max", 211), wild()), Some(false));
        assert_eq!(fits(&song("Born To Be Wild - Steppenwolf lyrics", "Max", 213), wild()), Some(false));
        assert_eq!(fits(&song("Steppenwolf - Born To Be Wild (cover)", "Max", 211), wild()), None);
        assert_eq!(fits(&song("Steppenwolf - Born To Be Wild", "Max", 0), wild()), None);
    }

    #[test]
    fn only_the_same_recording_matches() {
        let same = |a, b, c, d| same_song(a, b, c, d);
        assert!(same("Glimpse of Us", "Joji", "Glimpse Of Us", "JOJI"));
        assert!(same("Joji - Glimpse of Us (Official Video)", "Joji", "Glimpse of Us", "Joji"));
        assert!(same("Déjà Vu", "Beyoncé, JAY-Z", "Deja Vu (feat. Jay-Z)", "Beyonce"));
        assert!(same("أحبك", "كاظم الساهر", "احبك", "كاظم الساهر"));
        assert!(same("Song - Remastered 2011", "A", "Song", "A and B"));
        assert!(!same("Glimpse of Us", "Joji", "Glimpse of Us (Live)", "Joji"));
        assert!(!same("Glimpse of Us", "Joji", "Glimpse of Us - Remix", "Joji"));
        assert!(!same("Joji - Run", "Joji", "Joji - Sanctuary", "Joji"));
        assert!(!same("Glimpse of Us", "Joji", "Glimpse of Us", "Someone"));
        assert!(!same("Glimpse of Us", "Joji", "Glimpse of Us", ""));
        assert!(same("Iris", "Goo Goo Dolls", "Iris", "The Goo Goo Dolls"));
        assert_eq!(valid_isrc(" uswb12201789 ").as_deref(), Some("USWB12201789"));
        assert_eq!(valid_isrc("USWB1220178"), None);
    }

    #[test]
    fn odd_manifests_are_harmless() {
        assert!(Manifest::read(&json!({ "name": "no id" })).is_none());
        let m = Manifest::read(&json!({
            "id": 5, "name": "N".repeat(500), "resources": ["Search", 3, "lyrics"],
            "settings": [{ "key": "deezerArl" }, { "nokey": 1 }, "x", { "key": "q", "type": "SELECT", "default": 5, "options": [{ "value": 5, "label": "High" }, {}] }, { "key": "author" }],
        }))
        .unwrap();
        assert_eq!((m.id.as_str(), m.name.len(), m.fields.len()), ("5", 60, 3));
        assert!(m.copies() && m.lyrics() && m.fields[0].secret() && !m.fields[1].secret() && !m.fields[2].secret());
        assert_eq!((m.fields[1].default.as_deref(), m.fields[1].options.len()), (Some("5"), 1));
    }

    #[test]
    fn the_list_is_kept_locked() {
        let file = std::env::temp_dir().join(format!("telemusic-addons-{}.bin", std::process::id()));
        let mut a = Addons::open(file.clone()).unwrap();
        let manifest = Manifest::read(&json!({ "id": "x", "name": "X", "resources": ["search"] })).unwrap();
        a.change(|l| {
            l.push(Addon {
                base: "https://a.b/very-secret-key".into(),
                manifest,
                on: true,
                settings: BTreeMap::from([("k".into(), "hidden".into())]),
            })
        })
        .unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert!(!bytes.windows(6).any(|w| w == b"secret" || w == b"hidden"));
        let again = Addons::open(file.clone()).unwrap();
        assert_eq!(
            (again.list[0].base.as_str(), again.list[0].settings["k"].as_str()),
            ("https://a.b/very-secret-key", "hidden")
        );
        // One that can't be read is put aside.
        std::fs::write(&file, b"garbage").unwrap();
        assert!(Addons::open(file.clone()).unwrap().list.is_empty() && !file.exists());
        std::fs::remove_file(file.with_extension("unreadable")).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finds_a_copy_by_searching() {
        let file: Vec<u8> = b"fLaC".iter().copied().chain((0..5000).map(|i| i as u8)).collect();
        let whole = file.clone();
        let tries = std::sync::atomic::AtomicU32::new(0);
        let (at, asked) = server(move |path| match path.split('?').next().unwrap() {
            "/k/manifest.json" => say(json!({ "id": "t", "name": "Test", "resources": ["search", "stream", "lyrics"], "settings": [{ "key": "quality", "default": "best" }] })),
            "/k/search" => say(json!({ "tracks": [
                { "id": "live", "title": "Run (Live)", "artist": "Joji", "duration": 200 },
                { "id": "long", "title": "Run", "artist": "Joji", "duration": 260 },
                { "id": "a/1", "title": "Run", "artist": "Joji", "duration": 201 }] })),
            "/k/stream/a%2F1" if tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 => (503, "Retry-After: 1\r\n".into(), vec![]),
            "/k/stream/a%2F1" => say(json!({ "url": "http://localhost:1/never", "streamURL": "x", "notice": { "message": "Key expires\nsoon" } })),
            "/k/lyrics" => say(json!({ "lyrics": "[00:01.00]One\n[00:02.00]Two" })),
            _ => (200, String::new(), file.clone()),
        })
        .await;
        let addon = asker(vec![]).read(&format!("{at}/k/manifest.json")).await.unwrap();
        let ask = asker(vec![addon.clone()]);
        let track = ask.track(&addon, &song("Run", "Joji", 200), None, &[]).await.unwrap().unwrap();
        assert_eq!(track.id, "a/1");
        // Its file is unreachable: trouble, not a miss.
        assert!(ask.copy(&addon, track).await.is_err());
        assert_eq!(ask.live().notes["t"], "Key expires soon");
        assert!(
            asked.lock().unwrap().iter().any(|p| p.starts_with("/k/search?quality=best&q=Joji+Run&limit=10")),
            "{asked:?}"
        );
        let direct = Track { url: Some(format!("{at}/file")), ..Track::read(&json!({ "id": 1 })).unwrap() };
        let copy = ask.copy(&addon, direct).await.unwrap().unwrap();
        assert_eq!((copy.ext, copy.size, copy.from.as_str()), ("flac", 5004, "Test"));
        assert_eq!(copy.from(1000).await.unwrap().bytes().await.unwrap(), whole[1000..]);
        let words = ask.lyrics("Run", "Joji").await.unwrap();
        assert!(words.0.is_empty() && words.1.contains("Two"));
        // Lyrics requests don't carry the settings.
        assert!(asked.lock().unwrap().iter().any(|p| p == "/k/lyrics?artist=Joji&title=Run"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn looks_once_and_remembers() {
        let (at, asked) = server(|path| match path.split('?').next().unwrap() {
            "/manifest.json" => say(json!({ "id": "t", "name": "Test", "resources": ["search"] })),
            "/mp3" => (200, String::new(), vec![b'I'; 100]),
            _ => say(json!({ "tracks": [] })),
        })
        .await;
        let addon = asker(vec![]).read(&at).await.unwrap();
        let ask = asker(vec![addon.clone()]);
        let s = song("Run", "Joji", 200);
        tokio::join!(ask.look(&s), ask.look(&s));
        assert!(ask.known(7).is_none() && ask.live().misses.contains_key(&7));
        let before = asked.lock().unwrap().len();
        ask.look(&s).await;
        assert_eq!((asked.lock().unwrap().len(), before), (before, 2));
        // Something lossy isn't a better copy.
        let lossy = Track {
            url: Some(format!("{at}/mp3")),
            format: "flac".into(),
            ..Track::read(&json!({ "id": 1 })).unwrap()
        };
        assert!(ask.copy(&addon, lossy).await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_from_outside_cannot_reach_home() {
        let (at, asked) = server(|_| (302, "Location: http://192.168.1.1/admin\r\n".into(), vec![])).await;
        let http = asker(vec![]).http;
        let home = Url::parse(&at).unwrap();
        assert_eq!(
            fetch(&http, &home, false, None, Duration::from_secs(2)).await.unwrap_err().why,
            "The addon sent a link to a home address."
        );
        assert!(asked.lock().unwrap().is_empty());
        let (round, _) = server(|_| (302, "Location: /again\r\n".into(), vec![])).await;
        assert!(
            fetch(&http, &Url::parse(&round).unwrap(), true, None, Duration::from_secs(2))
                .await
                .unwrap_err()
                .why
                .contains("circles")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_that_never_answers_is_left_alone() {
        let manifest = Manifest::read(&json!({ "id": "x", "name": "X", "resources": ["search"] })).unwrap();
        let addon = Addon { base: "http://127.0.0.1:1".into(), manifest, on: true, settings: BTreeMap::new() };
        let ask = asker(vec![addon.clone()]);
        for _ in 0..PAUSE_AFTER {
            assert!(!ask.paused("x"));
            assert!(ask.ask(&addon, &["search"], vec![], true).await.is_err());
        }
        assert!(ask.paused("x"));
    }

    // Asks Deezer: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_isrc() {
        assert_eq!(
            isrc_of(&asker(vec![]).http, &song("Glimpse of Us", "Joji", 233)).await.as_deref(),
            Some("USWB12201789")
        );
    }
}
