//! The YouTube Music account: its session, kept locked with this Windows account's key, and what
//! the app does with it. Requests go out as the account while one is signed in (see `headers`).
use crate::{Core, View, addons, card, model, sign_in, themes, with, youtube};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use slint::ComponentHandle;
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::oneshot;

pub const MUSIC: &str = "https://music.youtube.com/";
const ORIGIN: &str = "https://music.youtube.com";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub cookies: String,
    /// Which of the browser's accounts, and the id of a brand account in it.
    pub user: String,
    pub page: String,
    pub visitor: String,
    pub name: String,
    pub photo: String,
    /// When YouTube stopped knowing it, in seconds since 1970. 0: it's in use.
    pub over: u64,
}

static NOW: RwLock<Option<Session>> = RwLock::new(None);
/// YouTube answered as if nobody were signed in.
static ENDED: AtomicBool = AtomicBool::new(false);
/// The cookies on disk are older than the ones in use.
static RENEWED: AtomicBool = AtomicBool::new(false);
/// How long after YouTube says a session is over it's asked again, before it's believed. It says so
/// too when it turns a busy connection away.
const DOUBTS: [Duration; 2] = if cfg!(debug_assertions) {
    [Duration::from_secs(1), Duration::from_secs(1)]
} else {
    [Duration::from_secs(60), Duration::from_secs(300)]
};

/// YouTube's own pages have the short-lived cookies changed this often. Without that a session is
/// over within hours, however much it's used.
const CHANGE_EVERY: u64 = if cfg!(debug_assertions) { 5 } else { 600 };
/// When they're due to be changed next, in seconds since 1970.
static CHANGE_AT: AtomicU64 = AtomicU64::new(0);
/// Held while they're being changed, so requests wait for the new ones.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// How long a session YouTube no longer knows is kept, and how often it's tried again.
const KEEP_FOR: u64 = 3 * 24 * 3600;
const TRY_AGAIN: Duration = Duration::from_secs(if cfg!(debug_assertions) { 3 } else { 1800 });

static DIARY: OnceLock<PathBuf> = OnceLock::new();

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What happens to the session goes in a small file beside it, without any of its secrets, so there's
/// something to go by when it ends early.
fn note(what: &str) {
    let Some(file) = DIARY.get() else { return };
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = lines[lines.len().saturating_sub(300)..].join("\n");
    if !kept.is_empty() {
        kept.push('\n');
    }
    _ = std::fs::write(file, format!("{kept}{} {what}\n", seconds()));
}

pub fn current() -> Option<Session> {
    NOW.read().unwrap().clone()
}

pub fn signed_in() -> bool {
    NOW.read().unwrap().is_some()
}

pub fn ended() {
    if !ENDED.swap(true, Ordering::Relaxed) {
        note("an answer came as if nobody were signed in");
    }
}

/// Asks Google for new short-lived cookies in place of the session's, as an open YouTube page does.
async fn change(http: &reqwest::Client, s: &Session) -> Result<Vec<(String, String)>> {
    let answer = http
        .post(youtube::cookie_changer())
        .header("User-Agent", youtube::AGENT)
        .header("Content-Type", "application/json")
        .header("Origin", "https://accounts.youtube.com")
        .header("Cookie", &s.cookies)
        .timeout(Duration::from_secs(10))
        .body(r#"[000,"-0000000000000000000"]"#)
        .send()
        .await?
        .error_for_status()?;
    Ok(given(answer.headers()))
}

/// Has the session's short-lived cookies changed if it's time. Comes before a request as the account:
/// after hours without the app the ones on disk are too old for anything else.
pub async fn fresh(http: &reqwest::Client) {
    let due = || {
        let (now, at) = (seconds(), CHANGE_AT.load(Ordering::Relaxed));
        // Further off than it's ever set: the clock was put back.
        now >= at || at > now + CHANGE_EVERY
    };
    if !signed_in() || !due() {
        return;
    }
    let _one = CHANGING.lock().await;
    let Some(s) = current().filter(|_| due()) else { return };
    let wait = match change(http, &s).await {
        Ok(new) => {
            let names: Vec<&str> = new.iter().map(|c| c.0.as_str()).collect();
            note(&format!("cookies changed: {}", if names.is_empty() { "none".into() } else { names.join(" ") }));
            renew(&s, new.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            CHANGE_EVERY
        }
        Err(e) => {
            let status = e.downcast_ref::<reqwest::Error>().and_then(|e| e.status());
            note(&format!("cookies not changed: {}", status.map_or("no answer".into(), |s| s.to_string())));
            // Refused or not, the session may still be good for requests: their answers say when it isn't.
            CHANGE_EVERY.min(60)
        }
    };
    // Someone else may have signed in meanwhile, whose cookies are still to be changed.
    if current().is_some_and(|now| secret(&now.cookies) == secret(&s.cookies)) {
        CHANGE_AT.store(seconds() + wait, Ordering::Relaxed);
    }
}

/// The session YouTube no longer knew, if it does again.
async fn revive(http: &reqwest::Client, mut s: Session) -> Result<Option<Session>> {
    if let Ok(new) = change(http, &s).await {
        s.cookies = merged(&s.cookies, new.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    s.over = 0;
    Ok(youtube::profile(http, &s).await?.map(|_| s))
}

/// The cookie YouTube's own pages sign their requests with.
pub fn secret(cookies: &str) -> Option<&str> {
    let find = |name: &str| {
        cookies
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .find(|(k, v)| *k == name && !v.is_empty())
            .map(|c| c.1)
    };
    find("SAPISID").or_else(|| find("__Secure-3PAPISID")).or_else(|| find("__Secure-1PAPISID"))
}

/// `cookies` with the new ones in place of those they renew.
fn merged<'a>(cookies: &str, new: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut all: Vec<(&str, &str)> = cookies.split(';').filter_map(|c| c.trim().split_once('=')).collect();
    for (k, v) in new {
        // An emptied cookie is a sign-out, which is only believed once it's been asked about.
        if k.is_empty() || v.is_empty() || v == "EXPIRED" || format!("{k}{v}").contains([';', '\r', '\n', '\t']) {
            continue;
        }
        match all.iter_mut().find(|c| c.0 == k) {
            Some(c) => c.1 = v,
            None => all.push((k, v)),
        }
    }
    all.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}

/// YouTube changes some of a session's cookies as it's used, and ends the session of who goes on
/// with the old ones. `of` is the session the new ones were given to.
pub fn renew<'a>(of: &Session, new: impl Iterator<Item = (&'a str, &'a str)>) {
    let mut now = NOW.write().unwrap();
    let Some(s) = now.as_mut().filter(|s| secret(&s.cookies) == secret(&of.cookies)) else { return };
    let cookies = merged(&s.cookies, new);
    if cookies != s.cookies && secret(&cookies) == secret(&s.cookies) {
        s.cookies = cookies;
        RENEWED.store(true, Ordering::Relaxed);
    }
}

/// The names and values in an answer's Set-Cookie headers.
pub fn given(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let all = headers.get_all("set-cookie").iter().filter_map(|h| h.to_str().ok());
    all.filter(|c| !c.to_lowercase().replace(' ', "").contains(";max-age=0"))
        .filter_map(|c| c.split(';').next()?.trim().split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn signature(time: u64, secret: &str) -> String {
    let hash: String = Sha1::digest(format!("{time} {secret} {ORIGIN}")).iter().map(|b| format!("{b:02x}")).collect();
    format!("SAPISIDHASH {time}_{hash}")
}

/// What makes a request to YouTube Music the account's.
pub fn headers(s: &Session) -> Vec<(&'static str, String)> {
    let time = seconds();
    let mut out = vec![
        ("Cookie", s.cookies.clone()),
        ("Authorization", signature(time, secret(&s.cookies).unwrap_or_default())),
        ("X-Origin", ORIGIN.into()),
        ("X-Goog-AuthUser", if s.user.is_empty() { "0".into() } else { s.user.clone() }),
    ];
    out.extend(
        [("X-Goog-PageId", &s.page), ("X-Goog-Visitor-Id", &s.visitor)]
            .into_iter()
            .filter(|h| !h.1.is_empty())
            .map(|(k, v)| (k, v.clone())),
    );
    out
}

/// A session from a Cookie header copied out of a browser.
fn pasted(text: &str) -> Result<Session> {
    let text = text.trim();
    let cookies = text.get(..7).filter(|p| p.eq_ignore_ascii_case("cookie:")).map_or(text, |_| text[7..].trim());
    if secret(cookies).is_none() || cookies.chars().any(|c| !(' '..='~').contains(&c)) {
        bail!("That isn't the whole Cookie header of a signed-in YouTube Music page.");
    }
    Ok(Session { cookies: cookies.into(), ..Default::default() })
}

/// The cookies in the file yt-dlp reads them from. The file goes when this is dropped.
pub struct CookieFile(pub PathBuf, Session);

const COOKIE_FILE: &str = "telemusic-yt-";

impl CookieFile {
    pub fn new(s: &Session) -> Result<Self> {
        let file =
            Self(std::env::temp_dir().join(format!("{COOKIE_FILE}{:016x}.txt", rand::random::<u64>())), s.clone());
        std::fs::write(&file.0, netscape(&s.cookies))?;
        Ok(file)
    }
}

impl Drop for CookieFile {
    fn drop(&mut self) {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        renew(&self.1, written(&self.1.cookies, &text).into_iter());
        _ = std::fs::remove_file(&self.0);
    }
}

/// What yt-dlp changed of the cookies it was given. The others may be older than the session's by
/// now, and those of a page that knew nobody are a stranger's.
fn written<'a>(sent: &str, file: &'a str) -> Vec<(&'a str, &'a str)> {
    let had: HashMap<&str, &str> = sent.split(';').filter_map(|c| c.trim().split_once('=')).collect();
    let now: Vec<(&str, &str)> = file
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.trim_start_matches("#HttpOnly_").split('\t').collect();
            (c.len() == 7 && c[0].ends_with("youtube.com")).then(|| (c[5], c[6]))
        })
        .collect();
    if had.contains_key("LOGIN_INFO") && !now.iter().any(|c| c.0 == "LOGIN_INFO" && !c.1.is_empty()) {
        return vec![];
    }
    now.into_iter().filter(|(k, v)| had.get(k) != Some(v)).collect()
}

fn netscape(cookies: &str) -> String {
    let lines = cookies
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .map(|(k, v)| format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{k}\t{v}\n"));
    format!("# Netscape HTTP Cookie File\n{}", lines.collect::<String>())
}

/// The browser lets go of its files a moment after it closes.
async fn sweep(folder: PathBuf) {
    for _ in 0..40 {
        if !folder.exists() || std::fs::remove_dir_all(&folder).is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Opens the sign-in window and waits for it. None: it was closed.
async fn ask(folder: PathBuf, colours: [String; 3]) -> Result<Option<Session>> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .arg(sign_in::FLAG)
        .arg(&folder)
        .args(colours)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let output = command.output().await?;
    let line = String::from_utf8_lossy(&output.stdout);
    let Some(v) = line.lines().rev().find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()) else {
        return Ok(None);
    };
    if let Some(e) = v["error"].as_str() {
        bail!("{e}");
    }
    Ok(Some(serde_json::from_value(v["session"].clone()).context("The sign-in window gave no session")?))
}

const LAPSED: &str = "YouTube ended the sign-in. Sign in again.";
const PRIVACY: [&str; 3] = ["PRIVATE", "UNLISTED", "PUBLIC"];

#[derive(Default)]
pub struct State {
    /// Goes up when the account changes, so an answer for the one before is dropped.
    pub turn: u64,
    pub likes: bool,
    /// The account's playlists, albums and artists show in Library.
    pub shown: bool,
    /// Who can see a new playlist: PRIVATE, UNLISTED or PUBLIC.
    pub privacy: String,
    checking: bool,
    /// How many times in a row YouTube knew nobody by the session, and when to ask again.
    doubts: usize,
    doubt_at: Option<Instant>,
    /// When a session YouTube no longer knew is tried again.
    again: Option<Instant>,
    cancel: Option<oneshot::Sender<()>>,
    /// Songs heard are added to the account's history.
    pub history: bool,
    /// The account's library, and when it was asked for.
    pub library: youtube::Library,
    /// The open page's playlist, if it's one of the account's own, and what its button saves.
    open: Option<(String, String)>,
    places: HashMap<String, String>,
    saving: Option<youtube::Saving>,
    asked: Option<Instant>,
}

impl Core {
    fn account_file(&self) -> PathBuf {
        self.data.join("youtube.bin")
    }

    pub fn open_account(&mut self) {
        self.account.likes = self.db.setting("youtube_likes").as_deref() == Some("1");
        self.app().set_yt_likes(self.account.likes);
        self.account.history = self.db.setting("youtube_history").as_deref() != Some("0");
        self.app().set_yt_history(self.account.history);
        self.account.shown = self.on("youtube_library", true);
        self.app().set_yt_shown(self.account.shown);
        let kept = self.db.setting("youtube_privacy").filter(|p| PRIVACY.contains(&p.as_str()));
        self.account.privacy = kept.unwrap_or_else(|| PRIVACY[0].into());
        self.app().set_yt_privacy(self.account.privacy.as_str().into());
        // Left by a crash.
        for f in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
            if f.file_name().to_string_lossy().starts_with(COOKIE_FILE) {
                _ = std::fs::remove_file(f.path());
            }
        }
        self.rt.spawn(sweep(self.data.join("sign-in")));
        _ = DIARY.set(self.data.join("youtube.log"));
        let kept = self.kept_session();
        if kept.as_ref().is_some_and(|s| s.over > 0) {
            self.account.again = Some(Instant::now());
            self.app().set_yt_error(LAPSED.into());
        }
        note(match &kept {
            None => "started, nobody signed in",
            Some(s) if s.over > 0 => "started with a session that was over",
            Some(_) => "started, signed in",
        });
        *NOW.write().unwrap() = kept.filter(|s| s.over == 0);
        self.show_account();
    }

    pub fn show_account(&self) {
        let (app, s) = (self.app(), current());
        app.set_yt_state(
            if self.account.cancel.is_some() {
                "waiting"
            } else if s.is_some() {
                "in"
            } else {
                "out"
            }
            .into(),
        );
        let s = s.unwrap_or_default();
        app.set_yt_name(s.name.into());
        app.set_yt_photo(s.photo.into());
    }

    fn kept_session(&self) -> Option<Session> {
        let bytes = addons::unlock(&std::fs::read(self.account_file()).ok()?).ok()?;
        serde_json::from_slice::<Session>(&bytes).ok().filter(|s| secret(&s.cookies).is_some())
    }

    fn keep_session(&mut self, s: &Session) -> Result<()> {
        let part = self.data.join("youtube.part");
        std::fs::write(&part, addons::lock(&serde_json::to_vec(s)?)?)?;
        Ok(std::fs::rename(part, self.account_file())?)
    }

    /// Pages made for someone else go.
    fn account_changed(&mut self) {
        ENDED.store(false, Ordering::Relaxed);
        (self.account.doubts, self.account.doubt_at) = (0, None);
        self.account.turn += 1;
        self.account.library = Default::default();
        self.show_yt_playlists();
        self.account.asked = None;
        (self.home, self.home_ids, self.picks) = (vec![], vec![], vec![]);
        self.show_account();
        if !matches!(self.view, View::Settings(_)) {
            self.show();
        }
    }

    pub fn yt_sign_in(&mut self) {
        if self.account.cancel.is_some() {
            return;
        }
        self.app().set_yt_error("".into());
        if self.offline {
            return self.app().set_yt_error("Offline Mode is on.".into());
        }
        let (stop, stopped) = oneshot::channel::<()>();
        self.account.cancel = Some(stop);
        self.show_account();
        let folder = self.data.join("sign-in");
        let colours = themes::window_colours(&self.ui);
        let work = async move {
            let answer = tokio::select! {
                r = ask(folder.clone(), colours) => r,
                _ = stopped => Ok(None),
            };
            tokio::spawn(sweep(folder));
            answer
        };
        self.spawn(work, |c, r| {
            c.account.cancel = None;
            c.show_account();
            match r {
                Ok(Some(s)) => c.yt_enter(s),
                Ok(None) => {}
                Err(e) => c.app().set_yt_error(format!("{e:#}").into()),
            }
        });
    }

    /// Takes the session if YouTube Music says whose it is.
    pub fn yt_enter(&mut self, mut s: Session) {
        self.app().set_yt_busy(true);
        self.app().set_yt_error("".into());
        let http = self.http.clone();
        let work = async move {
            (s.name, s.photo) = youtube::profile(&http, &s).await?.context("nobody is signed in there")?;
            anyhow::Ok(s)
        };
        self.spawn(work, |c, r| {
            c.app().set_yt_busy(false);
            match r.and_then(|s| c.keep_session(&s).map(|()| s)) {
                Ok(s) => {
                    c.toast(format!("Signed in to YouTube Music as {}", s.name));
                    c.likes_belong_to(&s.name);
                    youtube::look_for_better();
                    // Google ties some sessions to the browser they began in, and those can't be kept up.
                    let tied = s.cookies.contains("PSIDRTS=");
                    note(if tied { "signed in, tied to the browser" } else { "signed in" });
                    c.use_session(s);
                }
                Err(e) => c.app().set_yt_error(format!("YouTube Music didn't take the sign-in: {e:#}").into()),
            }
        });
    }

    fn use_session(&mut self, s: Session) {
        CHANGE_AT.store(0, Ordering::Relaxed);
        self.account.again = None;
        *NOW.write().unwrap() = Some(s);
        self.account_changed();
    }

    pub fn yt_sign_out(&mut self) {
        note("signed out");
        self.account.again = None;
        *NOW.write().unwrap() = None;
        self.forget_likes();
        if let Err(e) = std::fs::remove_file(self.account_file())
            && e.kind() != std::io::ErrorKind::NotFound
        {
            self.app().set_yt_error(format!("The saved sign-in couldn't be deleted: {e}").into());
        }
        _ = self.db.set_account_likes(&[]);
        self.account_changed();
    }

    /// YouTube knows nobody by the session. It's put aside, not forgotten: it's tried again later.
    fn yt_lapse(&mut self) {
        let Some(mut s) = current() else { return };
        note("the session is over");
        s.over = seconds();
        _ = self.keep_session(&s);
        *NOW.write().unwrap() = None;
        self.account.again = Some(Instant::now() + TRY_AGAIN);
        self.account_changed();
        self.app().set_yt_error(LAPSED.into());
        self.toast("YouTube ended your sign-in. Sign in again in Settings.");
    }

    fn try_again(&mut self) {
        if self.account.again.is_none_or(|t| t > Instant::now()) || self.account.cancel.is_some() {
            return;
        }
        self.account.again = Some(Instant::now() + TRY_AGAIN);
        let Some(s) = self.kept_session().filter(|s| s.over > 0) else {
            self.account.again = None;
            return;
        };
        if seconds().saturating_sub(s.over) > KEEP_FOR {
            self.account.again = None;
            _ = std::fs::remove_file(self.account_file());
            return;
        }
        self.account.checking = true;
        let (http, turn) = (self.http.clone(), self.account.turn);
        self.spawn(async move { revive(&http, s).await }, move |c, r| {
            c.account.checking = false;
            if c.account.turn == turn
                && !signed_in()
                && let Ok(Some(s)) = r
            {
                note("the session is known again");
                _ = c.keep_session(&s);
                c.app().set_yt_error("".into());
                c.use_session(s);
            }
        });
    }

    /// Keeps the session up. It's put aside only when YouTube, asked about just that, knows nobody by
    /// it, and says so again a few minutes later.
    pub fn check_account(&mut self) {
        if RENEWED.swap(false, Ordering::Relaxed)
            && let Some(s) = current()
            && self.keep_session(&s).is_err()
        {
            RENEWED.store(true, Ordering::Relaxed);
        }
        if self.account.checking || self.offline {
            return;
        }
        if !signed_in() {
            return self.try_again();
        }
        let http = self.http.clone();
        if seconds() >= CHANGE_AT.load(Ordering::Relaxed) && CHANGING.try_lock().is_ok() {
            self.rt.spawn(async move { fresh(&http).await });
        }
        if self.account.doubt_at.is_some_and(|t| t > Instant::now()) {
            return;
        }
        if !ENDED.swap(false, Ordering::Relaxed) && self.account.doubt_at.is_none() {
            return;
        }
        self.account.checking = true;
        let (http, turn) = (self.http.clone(), self.account.turn);
        let work = async move {
            // Old cookies may be all that's wrong.
            CHANGE_AT.store(0, Ordering::Relaxed);
            fresh(&http).await;
            let s = current().context("signed out")?;
            youtube::profile(&http, &s).await
        };
        self.spawn(work, move |c, r| {
            c.account.checking = false;
            if c.account.turn != turn {
                return;
            }
            match r {
                Ok(Some(_)) => {
                    note("asked: still signed in");
                    (c.account.doubts, c.account.doubt_at) = (0, None);
                }
                // No answer is no sign of anything.
                Err(_) => c.account.doubt_at = Some(Instant::now() + DOUBTS[0]),
                Ok(None) if c.account.doubts < DOUBTS.len() => {
                    note("asked: nobody is signed in");
                    c.account.doubt_at = Some(Instant::now() + DOUBTS[c.account.doubts]);
                    c.account.doubts += 1;
                }
                Ok(None) => c.yt_lapse(),
            }
        });
    }

    /// Asks for the account's playlists when they're a minute old, and shows the library again.
    pub fn load_yt_library(&mut self) {
        if self.offline || !signed_in() || self.account.asked.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        self.account.asked = Some(Instant::now());
        self.load_yt_likes();
        let (http, turn) = (self.http.clone(), self.account.turn);
        self.spawn(async move { youtube::library(&http).await }, move |c, r| {
            if let (Ok(library), true) = (r, c.account.turn == turn) {
                c.account.library = library;
                c.show_yt_playlists();
                if c.view == View::Library {
                    c.show_library();
                }
            }
        });
    }

    pub fn yt_cards(&self, kind: &str) -> Vec<crate::Card> {
        let l = &self.account.library;
        let cards = match kind {
            "Playlists" => &l.playlists,
            "Albums" => &l.albums,
            _ => &l.artists,
        };
        // The account's Liked Music is in Liked Songs.
        let cards = cards.iter().filter(|c| c.id != "VLLM" && !self.offline && self.account.shown);
        cards.cloned().map(card).collect()
    }

    /// Reads the account's likes, which show in Liked Songs beside the app's own.
    fn load_yt_likes(&mut self) {
        if !self.account.shown {
            return;
        }
        let (http, turn, changes) = (self.http.clone(), self.account.turn, self.likes.changes);
        self.spawn(async move { youtube::liked(&http).await }, move |c, r| {
            // What was read before a like changed here is old already.
            if let (Ok(songs), true) = (r, c.account.turn == turn && c.account.shown && c.likes.changes == changes) {
                c.keep_account_likes(&songs);
            }
        });
    }

    fn show_yt_playlists(&self) {
        let rows = self
            .account
            .library
            .editable
            .iter()
            .enumerate()
            .map(|(i, p)| crate::Playlist { id: i as i32, name: p.1.as_str().into() });
        self.app().set_yt_playlists(model(rows.collect()));
    }

    /// The buttons an open page of YouTube's has for the account. None: another page was opened.
    pub fn yt_page(&mut self, page: Option<(&str, &youtube::Page)>) {
        let own = page
            .and_then(|(id, _)| {
                self.account.library.editable.iter().find(|p| Some(p.0.as_str()) == id.strip_prefix("VL"))
            })
            .cloned();
        self.account.saving = page.filter(|_| own.is_none() && signed_in()).and_then(|p| p.1.saving.clone());
        self.account.places = page.map(|p| p.1.places.clone()).unwrap_or_default();
        let app = self.app();
        app.set_yt_own(own.is_some());
        app.set_yt_saving(
            self.account
                .saving
                .as_ref()
                .map_or("", |s| match (s.artist, s.on) {
                    (true, true) => "Subscribed",
                    (true, false) => "Subscribe",
                    (false, true) => "Saved",
                    (false, false) => "Save",
                })
                .into(),
        );
        self.account.open = own;
    }

    /// Runs a change to the account, then says how it went and asks for the library anew.
    fn yt_change<T: Send + 'static>(
        &mut self,
        work: impl Future<Output = Result<T>> + Send + 'static,
        then: impl FnOnce(&mut Core, T) + Send + 'static,
    ) {
        if self.offline {
            return self.toast("Offline Mode is on.");
        }
        let turn = self.account.turn;
        self.spawn(work, move |c, r| {
            if c.account.turn != turn {
                return;
            }
            match r {
                Ok(v) => {
                    c.account.asked = None;
                    c.load_yt_library();
                    then(c, v);
                }
                Err(e) => c.toast(format!("Not changed: {e:#}")),
            }
        });
    }

    /// The songs' ids on YouTube. One from Telegram or a file is looked for there first.
    fn yt_ids(&self, songs: Vec<i64>) -> impl Future<Output = Vec<String>> + Send + use<> {
        let songs: Vec<_> = songs.into_iter().filter_map(|id| self.db.song(id)).collect();
        let http = self.http.clone();
        async move {
            let mut out = vec![];
            for s in songs {
                out.extend(crate::app::youtube_key(&http, s).await.ok());
            }
            out
        }
    }

    pub fn yt_add(&mut self, at: usize, song: i32) {
        let Some((list, title)) = self.account.library.editable.get(at).cloned() else { return };
        let (songs, http) = (self.meant(song), self.http.clone());
        let (total, ids) = (songs.len(), self.yt_ids(songs));
        self.select_none();
        let work = async move {
            let ids = ids.await;
            if ids.is_empty() {
                bail!("not found on YouTube Music");
            }
            youtube::playlist_add(&http, &list, &ids).await?;
            Ok(ids.len())
        };
        self.yt_change(work, move |c, n| {
            c.toast(if n < total {
                format!("Added {n} of {total} to {title}. The rest aren't on YouTube Music.")
            } else {
                format!("Added to {title} on YouTube")
            })
        });
    }

    pub fn yt_new_playlist(&mut self, name: String, song: i32) {
        let (ids, http) = (self.yt_ids(self.meant(song)), self.http.clone());
        self.select_none();
        let (title, privacy) = (name.clone(), self.account.privacy.clone());
        let seen = match privacy.as_str() {
            "PUBLIC" => "everyone can see it",
            "UNLISTED" => "for anyone with the link",
            _ => "private",
        };
        let work = async move { youtube::playlist_create(&http, &title, &ids.await, &privacy).await };
        self.yt_change(work, move |c, _| c.toast(format!("Created {name} on YouTube, {seen}")));
    }

    pub fn yt_take_out(&mut self, song: i64) {
        let (Some((list, _)), Some(s)) = (self.account.open.clone(), self.db.song(song)) else { return };
        let Some(place) = self.account.places.get(&s.key).cloned() else { return };
        let http = self.http.clone();
        self.yt_change(async move { youtube::playlist_take_out(&http, &list, &s.key, &place).await }, move |c, ()| {
            c.toast("Removed from the YouTube playlist");
            c.show();
        });
    }

    pub fn yt_rename(&mut self, name: String) {
        let Some((list, _)) = self.account.open.clone() else { return };
        let (http, title) = (self.http.clone(), name.clone());
        self.yt_change(async move { youtube::playlist_rename(&http, &list, &title).await }, move |c, ()| {
            c.app().set_list_title(name.into())
        });
    }

    pub fn yt_delete(&mut self) {
        let Some((list, title)) = self.account.open.clone() else { return };
        let http = self.http.clone();
        self.yt_change(async move { youtube::playlist_delete(&http, &list).await }, move |c, ()| {
            c.toast(format!("Deleted {title} from YouTube"));
            c.view = View::Library;
            c.show();
        });
    }

    pub fn yt_save(&mut self) {
        let Some(s) = self.account.saving.clone() else { return };
        let (http, on, visit) = (self.http.clone(), !s.on, self.visit);
        let (artist, ask) = (s.artist, s);
        self.yt_change(async move { youtube::save(&http, &ask, on).await }, move |c, ()| {
            if c.visit == visit
                && let Some(s) = &mut c.account.saving
            {
                s.on = on;
                c.app().set_yt_saving(
                    match (artist, on) {
                        (true, true) => "Subscribed",
                        (true, false) => "Subscribe",
                        (false, true) => "Saved",
                        _ => "Save",
                    }
                    .into(),
                );
            }
        });
    }
}

pub fn connect(ui: &crate::MainWindow) {
    let app = ui.global::<crate::App>();
    app.on_yt_sign_in(|| _ = with(|c| c.yt_sign_in()));
    app.on_yt_cancel(|| _ = with(|c| c.account.cancel.take().map(|s| s.send(()))));
    app.on_yt_sign_out(|| _ = with(|c| c.yt_sign_out()));
    app.on_yt_paste(|text| {
        with(|c| match pasted(&text) {
            Ok(s) => c.yt_enter(s),
            Err(e) => c.app().set_yt_error(e.to_string().into()),
        });
    });
    app.on_yt_add(|at, song| _ = with(|c| c.yt_add(at as usize, song)));
    app.on_yt_take_out(|song| _ = with(|c| c.yt_take_out(song as i64)));
    app.on_yt_rename(|name| _ = with(|c| c.yt_rename(name.trim().to_owned())));
    app.on_yt_delete(|| _ = with(|c| c.yt_delete()));
    app.on_yt_new_playlist(|name, song| _ = with(|c| c.yt_new_playlist(name.trim().to_owned(), song)));
    app.on_yt_save(|| _ = with(|c| c.yt_save()));
    app.on_set_yt_shown(|on| {
        with(|c| {
            c.account.shown = on;
            c.keep("youtube_library", on);
            _ = c.db.set_account_likes(&[]);
            c.account.asked = None;
            c.app().set_yt_shown(on);
            c.show_counts();
        });
    });
    app.on_set_yt_privacy(|p| {
        with(|c| {
            if PRIVACY.contains(&p.as_str()) {
                _ = c.db.set_setting("youtube_privacy", &p);
                c.account.privacy = p.to_string();
                c.app().set_yt_privacy(p);
            }
        });
    });
    app.on_set_yt_history(|on| {
        with(|c| {
            c.account.history = on;
            _ = c.db.set_setting("youtube_history", if on { "1" } else { "0" });
            c.app().set_yt_history(on);
        });
    });
    app.on_set_yt_likes(|on| {
        with(|c| {
            c.account.likes = on;
            _ = c.db.set_setting("youtube_likes", if on { "1" } else { "0" });
            if !on {
                c.forget_likes();
            }
            c.app().set_yt_likes(on);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_like_the_site() {
        // sha1("1700000000 abc/def https://music.youtube.com"), worked out apart from this code.
        assert_eq!(
            signature(1_700_000_000, "abc/def"),
            "SAPISIDHASH 1700000000_523b01f033dd8ed738175261f406736fe239c73d"
        );
        assert_eq!(secret("A=1; __Secure-3PAPISID=x; SAPISID=y=z"), Some("y=z"));
        assert_eq!(secret("A=1; __Secure-1PAPISID=x"), Some("x"));
        assert_eq!(secret("XSAPISID=1; SAPISID="), None);
    }

    #[test]
    fn new_cookies_take_the_old_ones_place() {
        let new = [("SIDTS", "2"), ("SID", ""), ("SAPISID", "EXPIRED"), ("NEW", "n"), ("BAD", "a\r\nb")];
        assert_eq!(merged("SID=1; SIDTS=1; SAPISID=s=x", new.into_iter()), "SID=1; SIDTS=2; SAPISID=s=x; NEW=n");
        let mut h = reqwest::header::HeaderMap::new();
        for c in ["A=1=2; Domain=.youtube.com; Secure", "B=; Expires=Thu", "C=3; Max-Age=0; Path=/"] {
            h.append("set-cookie", c.parse().unwrap());
        }
        assert_eq!(given(&h), [("A".to_owned(), "1=2".to_owned()), ("B".to_owned(), String::new())]);
    }

    #[test]
    fn only_what_yt_dlp_changed_comes_back() {
        let line = |k: &str, v: &str| format!("#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\t{k}\t{v}\n");
        let sent = "SAPISID=s; LOGIN_INFO=l; TS=1; CC=1";
        let known = [line("SAPISID", "s"), line("LOGIN_INFO", "l"), line("TS", "1"), line("CC", "2")].concat();
        assert_eq!(written(sent, &known), [("CC", "2")]);
        // YouTube took the sign-in out: the rest are a stranger's cookies.
        assert!(written(sent, &[line("SAPISID", "s"), line("CC", "3")].concat()).is_empty());
        assert!(written(sent, "").is_empty());
        assert_eq!(written("SAPISID=s", &line("CC", "2")), [("CC", "2")]);
    }

    #[test]
    fn takes_a_copied_header() {
        assert_eq!(pasted("  Cookie: SID=1; SAPISID=2 \n").unwrap().cookies, "SID=1; SAPISID=2");
        assert_eq!(pasted("SAPISID=2").unwrap().cookies, "SAPISID=2");
        for bad in ["", "SID=1", "SAPISID=2\r\nX-Evil: 1", "كوكي"] {
            assert!(pasted(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_cookie_file_goes_away() {
        let f = CookieFile::new(&Session { cookies: "A=1; SAPISID=b=c".into(), ..Default::default() }).unwrap();
        let (path, text) = (f.0.clone(), std::fs::read_to_string(&f.0).unwrap());
        assert!(
            text.ends_with(".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tb=c\n") && text.lines().count() == 3,
            "{text}"
        );
        drop(f);
        assert!(!path.exists());
    }

    #[test]
    #[cfg(windows)]
    fn the_session_is_locked() {
        let s = serde_json::to_vec(&Session { cookies: "SAPISID=very-secret".into(), ..Default::default() }).unwrap();
        let kept = addons::lock(&s).unwrap();
        assert!(!kept.windows(11).any(|w| w == b"very-secret"));
        assert_eq!(addons::unlock(&kept).unwrap(), s);
    }
}
