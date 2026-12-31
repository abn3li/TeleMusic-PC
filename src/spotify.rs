//! The user's own Spotify account, read-only, the way Spotify offers it to apps: its own page
//! asks in the browser, for an app the user made at developer.spotify.com, and answers to this
//! PC. No password or secret is involved. Playlists are then imported like a public link's.
use crate::{Core, addons, import::Track, model, with};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};

/// Spotify wants this exact address in the user's app.
pub const REDIRECT: &str = "http://127.0.0.1:8898/spotify";
const PORT: u16 = 8898;
const SCOPES: &str = "user-library-read playlist-read-private playlist-read-collaborative";
const LIKED: &str = "liked";

fn accounts() -> String {
    #[cfg(debug_assertions)]
    if let Ok(s) = std::env::var("TELEMUSIC_SPOTIFY") {
        return s;
    }
    "https://accounts.spotify.com".into()
}

fn api() -> String {
    #[cfg(debug_assertions)]
    if let Ok(s) = std::env::var("TELEMUSIC_SPOTIFY") {
        return s;
    }
    "https://api.spotify.com".into()
}

struct Keys {
    client: String,
    refresh: String,
    /// The short-lived key, and when it's no good any more.
    access: Option<(String, Instant)>,
    file: PathBuf,
}

impl Keys {
    fn keep(&self) -> Result<()> {
        let part = self.file.with_extension("part");
        std::fs::write(&part, addons::lock(self.refresh.as_bytes())?)?;
        Ok(std::fs::rename(part, &self.file)?)
    }

    fn take(&mut self, v: &Value) -> Result<String> {
        let access = v["access_token"].as_str().context("Spotify gave no key")?.to_owned();
        self.access = Some((
            access.clone(),
            Instant::now() + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60)),
        ));
        // Spotify changes it now and then, and the old one stops working.
        if let Some(r) = v["refresh_token"].as_str().filter(|r| !r.is_empty() && *r != self.refresh) {
            self.refresh = r.to_owned();
            self.keep()?;
        }
        Ok(access)
    }
}

#[derive(Clone)]
pub struct Playlist {
    id: String,
    name: String,
    count: i64,
    /// Whose album it is; None for a playlist.
    by: Option<String>,
}

#[derive(Default)]
pub struct State {
    keys: Option<Arc<Mutex<Keys>>>,
    pub playlists: Vec<Playlist>,
    waiting: Option<tokio::task::AbortHandle>,
    turn: u64,
}

fn secret(bytes: usize) -> String {
    URL_SAFE_NO_PAD.encode((0..bytes).map(|_| rand::random::<u8>()).collect::<Vec<_>>())
}

fn ask_url(client: &str, verifier: &str, state: &str) -> Result<reqwest::Url> {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let q = [
        ("client_id", client),
        ("response_type", "code"),
        ("redirect_uri", REDIRECT),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
        ("scope", SCOPES),
        ("state", state),
    ];
    Ok(reqwest::Url::parse_with_params(&format!("{}/authorize", accounts()), q)?)
}

/// Waits for Spotify's page to come back to this PC, and gives the code it brought.
async fn answer(listener: TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut s, _) = listener.accept().await?;
        let mut head = vec![0; 8192];
        let mut n = 0;
        while n < head.len() && !head[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            match tokio::time::timeout(Duration::from_secs(5), s.read(&mut head[n..])).await {
                Ok(Ok(k)) if k > 0 => n += k,
                _ => break,
            }
        }
        let found = read_answer(&String::from_utf8_lossy(&head[..n]), state);
        let (status, text) = match &found {
            None => ("404 Not Found", "Nothing here."),
            Some(Ok(_)) => ("200 OK", "Done. You can close this page and go back to TeleMusic."),
            Some(Err(_)) => ("200 OK", "Spotify wasn't connected. You can close this page and go back to TeleMusic."),
        };
        let page = format!(
            "<!doctype html><meta charset=utf-8><title>TeleMusic</title><body style='font:18px system-ui;background:#1e1e2e;color:#cdd6f4;display:grid;place-items:center;height:90vh'>{text}"
        );
        _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes()).await;
        _ = s.shutdown().await;
        if let Some(r) = found {
            return r;
        }
    }
}

/// None for anything but Spotify's answer to this very question.
fn read_answer(head: &str, state: &str) -> Option<Result<String>> {
    let path = head.strip_prefix("GET ")?.split(' ').next()?;
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{path}")).ok().filter(|u| u.path() == "/spotify")?;
    let of = |k: &str| url.query_pairs().find(|q| q.0 == k).map(|q| q.1.into_owned());
    if of("state")? != state {
        return None;
    }
    Some(match (of("code"), of("error").as_deref()) {
        (Some(code), _) => Ok(code),
        (_, Some("access_denied")) => Err(anyhow::anyhow!("The sign-in was cancelled.")),
        (_, e) => Err(anyhow::anyhow!("Spotify said: {}", e.unwrap_or("nothing"))),
    })
}

async fn token(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Value> {
    let r = http.post(format!("{}/api/token", accounts())).form(form).timeout(Duration::from_secs(20)).send().await?;
    let ok = r.status().is_success();
    let v: Value = r.json().await.unwrap_or_default();
    if !ok {
        match v["error"].as_str() {
            Some("invalid_grant") => bail!("Spotify ended the sign-in. Sign in again."),
            Some("invalid_client") => bail!("Spotify doesn't know this Client ID."),
            _ => bail!("Spotify refused: {}", v["error_description"].as_str().unwrap_or("no reason given")),
        }
    }
    Ok(v)
}

async fn get(http: &reqwest::Client, keys: &Mutex<Keys>, url: &str) -> Result<Value> {
    // Its "next page" links come from its answers: the key goes to Spotify only.
    if !url.starts_with(&format!("{}/v1/", api())) {
        bail!("Spotify sent an odd link");
    }
    for attempt in 0..3 {
        let key = {
            let mut k = keys.lock().await;
            match k.access.clone().filter(|a| a.1 > Instant::now()) {
                Some(a) => a.0,
                None => {
                    let v = token(
                        http,
                        &[("grant_type", "refresh_token"), ("refresh_token", &k.refresh), ("client_id", &k.client)],
                    )
                    .await?;
                    k.take(&v)?
                }
            }
        };
        let r = http.get(url).bearer_auth(key).timeout(Duration::from_secs(20)).send().await?;
        match r.status().as_u16() {
            401 if attempt == 0 => keys.lock().await.access = None,
            429 if attempt < 2 => {
                let wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(3u64);
                if wait > 30 {
                    bail!("Spotify asks to wait a while. Try again later.");
                }
                tokio::time::sleep(Duration::from_secs(wait + 1)).await;
            }
            200 => return Ok(r.json().await?),
            code => {
                let v: Value = r.json().await.unwrap_or_default();
                bail!("Spotify refused ({code}): {}", v["error"]["message"].as_str().unwrap_or("no reason given"));
            }
        }
    }
    bail!("Spotify is busy. Try again in a minute.")
}

async fn pages(http: &reqwest::Client, keys: &Mutex<Keys>, first: String) -> Result<Vec<Value>> {
    let (mut url, mut out) = (Some(first), vec![]);
    while let Some(u) = url.filter(|_| out.len() < 10_000) {
        let v = get(http, keys, &u).await?;
        out.extend(v["items"].as_array().cloned().unwrap_or_default());
        url = v["next"].as_str().map(str::to_owned);
    }
    Ok(out)
}

fn track(v: &Value) -> Option<Track> {
    // Newer answers say "item" where older ones said "track"; an album's songs come bare.
    let t = [&v["track"], &v["item"]].into_iter().find(|t| t.is_object()).unwrap_or(v);
    let artists: Vec<&str> = t["artists"].as_array()?.iter().filter_map(|a| a["name"].as_str()).collect();
    let title = t["name"].as_str().filter(|n| !n.is_empty())?;
    Some(Track {
        title: title.to_owned(),
        artist: artists.join(", "),
        seconds: t["duration_ms"].as_i64().unwrap_or(0) / 1000,
    })
}

fn album(v: &Value) -> Option<Playlist> {
    let a = &v["album"];
    let by: Vec<&str> = a["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    Some(Playlist {
        id: a["id"].as_str()?.to_owned(),
        name: a["name"].as_str().filter(|n| !n.is_empty())?.to_owned(),
        count: a["total_tracks"].as_i64().unwrap_or(0),
        by: Some(by.join(", ")),
    })
}

async fn library(http: &reqwest::Client, keys: &Mutex<Keys>) -> Result<(String, Vec<Playlist>)> {
    let me = get(http, keys, &format!("{}/v1/me", api())).await?;
    let name = [&me["display_name"], &me["id"]]
        .into_iter()
        .filter_map(|n| n.as_str())
        .find(|n| !n.is_empty())
        .unwrap_or("Spotify")
        .to_owned();
    let liked = get(http, keys, &format!("{}/v1/me/tracks?limit=1", api())).await?;
    let mut out = vec![Playlist {
        id: LIKED.into(),
        name: "Liked Songs".into(),
        count: liked["total"].as_i64().unwrap_or(0),
        by: None,
    }];
    out.extend(pages(http, keys, format!("{}/v1/me/playlists?limit=50", api())).await?.iter().filter_map(|p| {
        let count = p["tracks"]["total"].as_i64().or(p["items"]["total"].as_i64()).unwrap_or(0);
        Some(Playlist {
            id: p["id"].as_str()?.to_owned(),
            name: p["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Playlist").to_owned(),
            count,
            by: None,
        })
    }));
    // Playlists still show when albums can't be read.
    let albums = pages(http, keys, format!("{}/v1/me/albums?limit=50", api())).await.unwrap_or_default();
    out.extend(albums.iter().filter_map(album));
    Ok((name, out))
}

/// The songs of a playlist or album of the account's, or its liked ones.
async fn songs(http: &reqwest::Client, keys: &Mutex<Keys>, p: &Playlist) -> Result<Vec<Track>> {
    let id = p.id.as_str();
    if p.by.is_some() {
        let list = pages(http, keys, format!("{}/v1/albums/{id}/tracks?limit=50", api())).await?;
        return Ok(list.iter().filter_map(track).collect());
    }
    if id == LIKED {
        return Ok(pages(http, keys, format!("{}/v1/me/tracks?limit=50", api()))
            .await?
            .iter()
            .filter_map(track)
            .collect());
    }
    let list = match pages(http, keys, format!("{}/v1/playlists/{id}/items?limit=50", api())).await {
        Ok(l) => l,
        // The address before Spotify renamed it.
        Err(e) if e.to_string().contains("(404)") || e.to_string().contains("(403)") => {
            pages(http, keys, format!("{}/v1/playlists/{id}/tracks?limit=50", api())).await.map_err(|_| e)?
        }
        Err(e) => return Err(e),
    };
    Ok(list.iter().filter_map(track).collect())
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(debug_assertions)]
    if std::env::var("TELEMUSIC_SPOTIFY").is_ok() {
        // The stand-in needs no one to click.
        let url = url.to_owned();
        tokio::spawn(async move { _ = reqwest::get(url).await });
        return Ok(());
    }
    std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn()?;
    Ok(())
}

impl Core {
    fn sp_file(&self) -> PathBuf {
        self.data.join("spotify.bin")
    }

    pub fn load_spotify(&mut self) {
        let client = self.db.setting("spotify_client").unwrap_or_default();
        let app = self.app();
        app.set_sp_client(client.as_str().into());
        app.set_sp_redirect(REDIRECT.into());
        let kept = std::fs::read(self.sp_file())
            .ok()
            .and_then(|b| addons::unlock(&b).ok())
            .and_then(|b| String::from_utf8(b).ok());
        if let Some(refresh) = kept.filter(|_| !client.is_empty()) {
            app.set_sp_name(self.db.setting("spotify_name").unwrap_or("Spotify".into()).into());
            app.set_sp_state("in".into());
            self.spotify.keys =
                Some(Arc::new(Mutex::new(Keys { client, refresh, access: None, file: self.sp_file() })));
        }
    }

    pub fn sp_sign_in(&mut self, client: String) {
        self.app().set_sp_error("".into());
        if client.len() != 32 || !client.chars().all(|c| c.is_ascii_hexdigit()) {
            return self.app().set_sp_error(
                "A Client ID is 32 letters and digits. It's on your app's page at developer.spotify.com.".into(),
            );
        }
        if self.offline {
            return self.app().set_sp_error("Offline Mode is on.".into());
        }
        if self.spotify.waiting.is_some() {
            return;
        }
        _ = self.db.set_setting("spotify_client", &client);
        self.app().set_sp_client(client.as_str().into());
        self.app().set_sp_state("waiting".into());
        let (http, file) = (self.http.clone(), self.sp_file());
        self.spotify.turn += 1;
        let turn = self.spotify.turn;
        let task = self.rt.spawn(async move {
            let work = async {
                let listener = TcpListener::bind(("127.0.0.1", PORT))
                    .await
                    .context("Another program is using port 8898 on this PC.")?;
                let (verifier, state) = (secret(48), secret(16));
                open_browser(ask_url(&client, &verifier, &state)?.as_str())?;
                let code = answer(listener, &state).await?;
                let v = token(
                    &http,
                    &[
                        ("grant_type", "authorization_code"),
                        ("code", &code),
                        ("redirect_uri", REDIRECT),
                        ("client_id", &client),
                        ("code_verifier", &verifier),
                    ],
                )
                .await?;
                let mut keys = Keys { client, refresh: String::new(), access: None, file };
                keys.take(&v)?;
                anyhow::Ok(keys)
            };
            let r = tokio::time::timeout(Duration::from_secs(300), work)
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("The sign-in took too long.")));
            crate::on_ui(move |c| {
                if c.spotify.turn != turn {
                    return;
                }
                c.spotify.waiting = None;
                match r {
                    Ok(keys) => {
                        c.spotify.keys = Some(Arc::new(Mutex::new(keys)));
                        c.app().set_sp_name("Spotify".into());
                        c.app().set_sp_state("in".into());
                        c.load_sp_library();
                    }
                    Err(e) => {
                        c.app().set_sp_state("out".into());
                        c.app().set_sp_error(format!("{e:#}").into());
                    }
                }
            });
        });
        self.spotify.waiting = Some(task.abort_handle());
    }

    fn sp_cancel(&mut self) {
        if let Some(t) = self.spotify.waiting.take() {
            t.abort();
        }
        self.spotify.turn += 1;
        self.app().set_sp_state("out".into());
    }

    pub fn sp_sign_out(&mut self) {
        self.sp_cancel();
        self.spotify.keys = None;
        self.spotify.playlists.clear();
        self.app().set_sp_playlists(model(vec![]));
        if let Err(e) = std::fs::remove_file(self.sp_file())
            && e.kind() != std::io::ErrorKind::NotFound
        {
            self.app().set_sp_error(format!("The saved sign-in couldn't be deleted: {e}").into());
        }
    }

    /// Asked for when the page opens.
    pub fn load_sp_library(&mut self) {
        let Some(keys) = self.spotify.keys.clone().filter(|_| !self.offline && !self.app().get_sp_busy()) else {
            return;
        };
        self.app().set_sp_busy(true);
        self.app().set_sp_error("".into());
        let (http, turn) = (self.http.clone(), self.spotify.turn);
        self.spawn(async move { library(&http, &keys).await }, move |c, r| {
            c.app().set_sp_busy(false);
            if c.spotify.turn != turn {
                return;
            }
            match r {
                Ok((name, lists)) => {
                    _ = c.db.set_setting("spotify_name", &name);
                    c.app().set_sp_name(name.into());
                    let rows = lists.iter().map(|p| crate::SpotifyRow {
                        name: p.name.as_str().into(),
                        count: {
                            let songs = if p.count == 1 { "1 song".into() } else { format!("{} songs", p.count) };
                            match &p.by {
                                Some(by) => format!("Album by {by}, {songs}").into(),
                                None => songs.into(),
                            }
                        },
                    });
                    c.app().set_sp_playlists(model(rows.collect()));
                    c.spotify.playlists = lists;
                }
                Err(e) => c.app().set_sp_error(format!("{e:#}").into()),
            }
        });
    }

    pub fn sp_import(&mut self, at: usize) {
        let (Some(keys), Some(p)) = (self.spotify.keys.clone(), self.spotify.playlists.get(at).cloned()) else {
            return;
        };
        let http = self.http.clone();
        // Not into the app's own Liked Songs: those are the user's stars here.
        let name = if p.id == LIKED { "Spotify Liked Songs".into() } else { p.name.clone() };
        self.import_tracks(async move { Ok((name, songs(&http, &keys, &p).await?)) });
    }
}

pub fn connect(ui: &crate::MainWindow) {
    let app = ui.global::<crate::App>();
    app.on_sp_sign_in(|id| _ = with(|c| c.sp_sign_in(id.trim().to_owned())));
    app.on_sp_cancel(|| _ = with(|c| c.sp_cancel()));
    app.on_sp_sign_out(|| _ = with(|c| c.sp_sign_out()));
    app.on_sp_import(|at| _ = with(|c| c.sp_import(at as usize)));
    app.on_sp_copy(|| {
        with(|c| {
            let done = arboard::Clipboard::new().and_then(|mut b| b.set_text(REDIRECT));
            c.toast(if done.is_ok() { "Address copied" } else { "Couldn't copy it" });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_its_own_answer_counts() {
        let get = |p: &str| read_answer(&format!("GET {p} HTTP/1.1\r\nHost: x\r\n\r\n"), "S1");
        assert_eq!(get("/spotify?code=abc&state=S1").unwrap().unwrap(), "abc");
        assert!(
            get("/spotify?code=abc&state=other").is_none()
                && get("/spotify?code=abc").is_none()
                && get("/favicon.ico").is_none()
                && get("/x?code=a&state=S1").is_none()
        );
        assert!(get("/spotify?error=access_denied&state=S1").unwrap().unwrap_err().to_string().contains("cancelled"));
        assert!(read_answer("", "S1").is_none());
    }

    #[test]
    fn asks_as_the_standard_says() {
        // The pair from RFC 7636.
        let u = ask_url("id", "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "s").unwrap();
        let of = |k: &str| u.query_pairs().find(|q| q.0 == k).unwrap().1.into_owned();
        assert_eq!(
            (of("code_challenge").as_str(), of("redirect_uri").as_str()),
            ("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", REDIRECT)
        );
        assert!(secret(48).len() == 64 && secret(16) != secret(16));
    }

    #[test]
    fn reads_songs() {
        let t = json!({"name": "Kite", "duration_ms": 61500, "artists": [{"name": "A"}, {"name": "B"}]});
        let a = track(&json!({"track": t})).unwrap();
        assert_eq!((a.title.as_str(), a.artist.as_str(), a.seconds), ("Kite", "A, B", 61));
        assert!(track(&json!({"item": t})).is_some() && track(&json!({"track": null})).is_none());
        assert_eq!(track(&t).unwrap().title, "Kite");
        let a = album(&json!({"album": {"id": "x", "name": "Sky", "total_tracks": 9, "artists": [{"name": "A"}]}}))
            .unwrap();
        assert_eq!((a.name.as_str(), a.count, a.by.as_deref()), ("Sky", 9, Some("A")));
    }
}
