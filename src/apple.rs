//! Apple Music's motion artwork: the clip some songs and albums have behind their cover. Its
//! catalogue takes the read-only token Apple's own web player hands every visitor, so no account
//! is signed in to. Apple is told the song's title, artist and album and this PC's country, once
//! for each song opened in the full player while Moving Covers is on. The token is read from the
//! player's script, kept until it runs out, and answers are kept beside the clips: most songs have
//! none, and without that every song would ask again.
use crate::{addons::same_song, db::Song, youtube::AGENT};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CATALOG: &str = "https://amp-api.music.apple.com/v1/catalog";
const BROWSE: &str = "https://music.apple.com/us/browse";
/// When the page changes shape, asking again for every song would fix nothing.
const TOKEN_RETRY: i64 = 30 * 60 * 1000;
const HIT_KEPT: i64 = 30 * 24 * 3600 * 1000;
const MISS_KEPT: i64 = 7 * 24 * 3600 * 1000;
const MOST_ANSWERS: usize = 3000;
/// A name with one of these in it belongs to a mix or a playlist, never to the song itself.
const COMPILATIONS: [&str; 5] = ["playlist", "essentials", "dj mix", "apple music", "today's hits"];

/// The square clip has the cover's own framing, so it lands exactly over the still artwork; the
/// tall one is framed differently and would jump. It's kept in case the square won't play.
const SHAPES: [&str; 4] = ["motionDetailSquare", "motionSquareVideo1x1", "motionDetailTall", "motionTallVideo3x4"];

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

/// This PC's country, which decides the shop asked. Apple takes two letters, lower case.
fn storefront() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::GetUserDefaultGeoName;
        let mut name = [0u16; 16];
        // SAFETY: the buffer's own length is passed, and only what was written is read.
        let n = unsafe { GetUserDefaultGeoName(&mut name) };
        let got = String::from_utf16_lossy(&name[..(n as usize).saturating_sub(1).min(name.len())]).to_lowercase();
        if got.len() == 2 && got.bytes().all(|b| b.is_ascii_lowercase()) {
            return got;
        }
    }
    "us".to_owned()
}

/// What's kept on disk: the token, and the answer for each song asked about.
#[derive(Default)]
struct Kept {
    token: String,
    /// When the token runs out, and when it's worth looking for one again.
    expiry: i64,
    no_token_until: i64,
    /// Song to (when asked, the clip, the one to fall back on). An empty link means "none".
    answers: BTreeMap<String, (i64, String, String)>,
}

impl Kept {
    fn read(folder: &Path) -> Self {
        let Ok(v) = std::fs::read(folder.join("apple.json")).map(|b| serde_json::from_slice::<Value>(&b)) else {
            return Self::default();
        };
        let Ok(v) = v else { return Self::default() };
        let answers = v["answers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, a)| {
                let at = a[0].as_i64()?;
                Some((k.clone(), (at, a[1].as_str()?.to_owned(), a[2].as_str().unwrap_or_default().to_owned())))
            })
            .collect();
        Self {
            token: v["token"].as_str().unwrap_or_default().to_owned(),
            expiry: v["expiry"].as_i64().unwrap_or_default(),
            no_token_until: v["no_token_until"].as_i64().unwrap_or_default(),
            answers,
        }
    }

    fn write(&self, folder: &Path) {
        let answers: serde_json::Map<String, Value> =
            self.answers.iter().map(|(k, a)| (k.clone(), serde_json::json!([a.0, a.1, a.2]))).collect();
        let v = serde_json::json!({
            "token": self.token, "expiry": self.expiry, "no_token_until": self.no_token_until, "answers": answers,
        });
        if std::fs::create_dir_all(folder).is_ok()
            && let Ok(text) = serde_json::to_vec(&v)
        {
            let part = folder.join("apple.part");
            if std::fs::write(&part, text).is_ok() {
                _ = std::fs::rename(part, folder.join("apple.json"));
            }
        }
    }

    /// The answer for this song while it's still fresh: Some(None) means "it has no clip".
    fn answer(&self, key: &str) -> Option<Option<(String, Option<String>)>> {
        let (at, url, other) = self.answers.get(key)?;
        let kept = if url.is_empty() { MISS_KEPT } else { HIT_KEPT };
        if now() - at > kept {
            return None;
        }
        Some((!url.is_empty()).then(|| (url.clone(), (!other.is_empty()).then(|| other.clone()))))
    }

    fn remember(&mut self, key: &str, found: Option<&(String, Option<String>)>) {
        if self.answers.len() >= MOST_ANSWERS {
            self.answers.clear();
        }
        let (url, other) =
            found.map_or((String::new(), String::new()), |f| (f.0.clone(), f.1.clone().unwrap_or_default()));
        self.answers.insert(key.to_owned(), (now(), url, other));
    }
}

/// A song's name for the list of answers, so the same song isn't asked about twice.
fn key_of(song: &Song) -> String {
    let plain = |t: &str| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    format!("{}|{}", plain(&song.title), plain(&song.artist))
}

async fn get(http: &reqwest::Client, url: &str, bearer: Option<&str>) -> Result<Option<String>> {
    if !url.starts_with("https://") {
        bail!("not a safe link");
    }
    let mut r = http.get(url).header("User-Agent", AGENT).timeout(Duration::from_secs(10));
    if let Some(token) = bearer {
        r = r
            .header("Authorization", format!("Bearer {token}"))
            .header("Origin", "https://music.apple.com")
            .header("Referer", "https://music.apple.com/");
    }
    let answer = r.send().await?;
    match answer.status().as_u16() {
        404 => Ok(None),
        200..=299 => Ok(Some(answer.text().await?)),
        code => bail!("HTTP {code}"),
    }
}

/// Every link in `page` that looks like the web player's own script.
fn scripts(page: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let safe = |c: char| c.is_ascii_alphanumeric() || "/-_.~".contains(c);
    for (at, _) in page.match_indices("/assets/index") {
        let path: String = page[at..].chars().take_while(|c| safe(*c)).collect();
        let path = path.trim_end_matches('.').to_owned();
        if path.ends_with(".js") && path.len() < 300 && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// Every token-shaped run of characters in a script, longest first: the real one carries the most.
fn tokens(script: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let part = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    for (at, _) in script.match_indices("eyJ") {
        let run: String = script[at..].chars().take_while(|c| part(*c) || *c == '.').collect();
        let bits: Vec<&str> = run.split('.').collect();
        if bits.len() >= 3 && bits[1].starts_with("ey") && bits[..3].iter().all(|b| !b.is_empty()) {
            let jwt = bits[..3].join(".");
            if jwt.len() < 4000 && !out.contains(&jwt) {
                out.push(jwt);
            }
        }
    }
    out
}

fn jwt_part(jwt: &str, which: usize) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    jwt.split('.')
        .nth(which)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// When the token runs out, in milliseconds, from its own middle part.
fn expiry_of(jwt: &str) -> Option<i64> {
    let body = jwt_part(jwt, 1);
    let at = body.find("\"exp\"")?;
    let digits: String = body[at + 5..]
        .chars()
        .skip_while(|c| *c == ':' || c.is_whitespace())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<i64>().ok().map(|s| s * 1000)
}

fn from_web_player(jwt: &str) -> bool {
    jwt_part(jwt, 0).contains("WebPlayKid") || jwt_part(jwt, 1).contains("AMPWebPlay")
}

/// The web player's token, read again only once it has run out.
async fn token(http: &reqwest::Client, folder: &Path, kept: &mut Kept) -> Result<String> {
    if !kept.token.is_empty() && now() < kept.expiry - 60_000 {
        return Ok(kept.token.clone());
    }
    if now() < kept.no_token_until {
        bail!("no token for now");
    }
    kept.no_token_until = now() + TOKEN_RETRY;
    kept.write(folder);
    let page = get(http, BROWSE, None).await?.context("Apple's page is gone")?;
    for path in scripts(&page) {
        let Ok(Some(script)) = get(http, &format!("https://music.apple.com{path}"), None).await else { continue };
        let found: Vec<(String, i64)> = tokens(&script)
            .into_iter()
            .filter_map(|t| Some((t.clone(), expiry_of(&t)?)))
            .filter(|t| t.1 > now())
            .collect();
        let Some((jwt, expiry)) = found.iter().find(|t| from_web_player(&t.0)).or_else(|| found.first()).cloned()
        else {
            continue;
        };
        (kept.token, kept.expiry, kept.no_token_until) = (jwt.clone(), expiry, 0);
        kept.write(folder);
        return Ok(jwt);
    }
    bail!("No token in Apple's player")
}

fn text(v: &Value, name: &str) -> String {
    v[name].as_str().filter(|s| *s != "null").unwrap_or_default().to_owned()
}

fn compilation(name: &str) -> bool {
    let lower = name.to_lowercase();
    COMPILATIONS.iter().any(|w| lower.contains(w))
}

/// How well a result fits, or None when it's another song or a playlist's artwork.
fn score(found: &Value, song: &Song) -> Option<i32> {
    let about = &found["attributes"];
    let (name, album) = (text(about, "name"), text(about, "albumName"));
    if compilation(&name) || compilation(&album) || name.is_empty() {
        return None;
    }
    if !same_song(&song.title, &song.artist, &name, &text(about, "artistName")) {
        return None;
    }
    let plain = |t: &str| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let same_name = plain(&name) == plain(&song.title);
    Some(i32::from(same_name) + 2 * i32::from(!song.album.is_empty() && plain(&song.album) == plain(&album)))
}

/// The clips an album or a song carries, as (the one to play, the one to fall back on).
fn clips(video: &Value) -> Option<(String, Option<String>)> {
    let mut found: Vec<String> = vec![];
    for shape in SHAPES {
        let url = text(&video[shape], "video");
        if url.starts_with("https://") && !found.contains(&url) {
            found.push(url);
        }
    }
    let mut found = found.into_iter();
    Some((found.next()?, found.next()))
}

fn album_id(found: &Value) -> Option<String> {
    let related = text(&found["relationships"]["albums"]["data"][0], "id");
    if !related.is_empty() {
        return (!related.starts_with("pl.")).then_some(related);
    }
    // Not asked for: the album the song's own page belongs to.
    let url = text(&found["attributes"], "url");
    let id = url.split("/album/").nth(1)?.split('?').next()?.rsplit('/').next()?.to_owned();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// The clips of a few albums, asked for together: Apple turns away those who ask too often.
async fn album_clips(
    http: &reqwest::Client,
    shop: &str,
    ids: &[String],
    bearer: &str,
) -> Result<Option<(String, Option<String>)>> {
    let url = format!("{CATALOG}/{shop}/albums?ids={}&extend=editorialVideo", ids.join(","));
    let Some(body) = get(http, &url, Some(bearer)).await? else { return Ok(None) };
    Ok(first_clip(&serde_json::from_str(&body)?, ids))
}

/// From the albums that came, the clip of the one that fits best.
fn first_clip(albums: &Value, ids: &[String]) -> Option<(String, Option<String>)> {
    let albums = albums["data"].as_array()?;
    ids.iter().find_map(|id| {
        let about = &albums.iter().find(|a| a["id"] == id.as_str())?["attributes"];
        if compilation(&text(about, "name")) { None } else { clips(&about["editorialVideo"]) }
    })
}

/// What to search for, in turn: all that's known, then only what every shop has in common.
fn terms(song: &Song) -> Vec<String> {
    let first = song.artist.split([',', '&', ';', '/']).next().unwrap_or_default().trim();
    let mut out = vec![
        [song.artist.as_str(), song.title.as_str(), song.album.as_str()].join(" ").trim().to_owned(),
        format!("{first} {}", crate::lyrics::clean(&song.title)).trim().to_owned(),
    ];
    out.dedup();
    out
}

/// Looks the song up at Apple, without the answers kept on disk.
async fn look(
    http: &reqwest::Client,
    folder: &Path,
    song: &Song,
    kept: &mut Kept,
) -> Result<Option<(String, Option<String>)>> {
    let bearer = token(http, folder, kept).await?;
    let shop = storefront();
    for term in terms(song) {
        let url = format!(
            "{CATALOG}/{shop}/search?types=songs&limit=10&extend=editorialVideo&include=albums&term={}",
            urlencoding(&term)
        );
        let body = match get(http, &url, Some(&bearer)).await {
            // A refused token is dropped, so the next song reads a fresh one.
            Err(e) if e.to_string() == "HTTP 401" => {
                (kept.token, kept.expiry) = (String::new(), 0);
                kept.write(folder);
                return Err(e);
            }
            other => other?,
        };
        let v: Value = serde_json::from_str(&body.unwrap_or("{}".into()))?;
        let mut ranked: Vec<(i32, &Value)> = v["results"]["songs"]["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((score(s, song)?, s)))
            .collect();
        // Not there under these words: the album's name may have led elsewhere.
        if ranked.is_empty() {
            continue;
        }
        ranked.sort_by_key(|r| -r.0);
        if let Some(clip) = ranked.iter().find_map(|(_, s)| clips(&s["attributes"]["editorialVideo"])) {
            return Ok(Some(clip));
        }
        let mut ids: Vec<String> = vec![];
        for id in ranked.iter().filter_map(|(_, s)| album_id(s)) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        return if ids.is_empty() { Ok(None) } else { album_clips(http, &shop, &ids, &bearer).await };
    }
    Ok(None)
}

/// What a query is allowed to carry; everything else is written as its bytes.
fn urlencoding(term: &str) -> String {
    let mut out = String::new();
    for b in term.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push('+'),
            _ => out += &format!("%{b:02X}"),
        }
    }
    out
}

/// The song's clip at Apple, or None when it has none. The answer is kept either way; a request
/// that got no answer at all isn't, so a broken network isn't remembered as "no clip".
pub async fn find(http: &reqwest::Client, folder: &Path, song: &Song) -> Result<Option<(String, Option<String>)>> {
    if song.title.trim().is_empty() || song.artist.trim().is_empty() {
        return Ok(None);
    }
    let folder = folder.to_owned();
    let (key, at) = (key_of(song), folder.clone());
    let mut kept = tokio::task::spawn_blocking(move || Kept::read(&at)).await?;
    if let Some(answer) = kept.answer(&key) {
        return Ok(answer);
    }
    let found = look(http, &folder, song, &mut kept).await?;
    kept.remember(&key, found.as_ref());
    let at = folder.clone();
    tokio::task::spawn_blocking(move || kept.write(&at)).await?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;

    fn song(title: &str, artist: &str, album: &str) -> Song {
        Song {
            id: 7,
            source: crate::db::Source::YouTube,
            key: "k".into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration: 200,
            art: String::new(),
            path: None,
            downloaded: false,
            liked: false,
            mime: String::new(),
        }
    }

    fn jwt(head: &str, body: &str) -> String {
        format!("{}.{}.sig", URL_SAFE_NO_PAD.encode(head), URL_SAFE_NO_PAD.encode(body))
    }

    #[test]
    fn the_best_album_with_a_clip_wins() {
        let a = |id: &str, name: &str, clip: &str| json!({"id": id, "attributes": {"name": name, "editorialVideo": {"motionDetailSquare": {"video": clip}}}});
        let v = json!({"data": [a("3", "Third", "https://x/3"), a("2", "DJ Mix", "https://x/2"), {"id": "1", "attributes": {"name": "First"}}]});
        let ids = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(first_clip(&v, &ids(&["1", "2", "3"])), Some(("https://x/3".into(), None)));
        assert_eq!(first_clip(&v, &ids(&["1", "2"])), None);
        assert_eq!(terms(&song("Kite", "One & Two", "Sky")), ["One & Two Kite Sky", "One Kite"]);
        assert_eq!(terms(&song("Kite", "One", "")), ["One Kite"]);
    }

    #[test]
    fn reads_the_player() {
        let page = r#"<script src="/assets/index-A1b2_c3.js"></script><link href="/assets/index-legacy~x9.js">
            <img src="/assets/other.png"><script src="/assets/index-A1b2_c3.js">"#;
        assert_eq!(scripts(page), ["/assets/index-A1b2_c3.js", "/assets/index-legacy~x9.js"]);
        let good = jwt(r#"{"alg":"ES256","kid":"WebPlayKid"}"#, r#"{"iss":"A","exp":2000000000}"#);
        let other = jwt(r#"{"alg":"ES256"}"#, r#"{"exp" : 1900000000}"#);
        let script = format!("a={other};b=\"{good}\";c=eyJ.broken");
        assert_eq!(tokens(&script), [other.clone(), good.clone()]);
        assert_eq!(expiry_of(&good), Some(2_000_000_000_000));
        assert_eq!(expiry_of(&other), Some(1_900_000_000_000));
        assert!(from_web_player(&good) && !from_web_player(&other));
        assert_eq!(expiry_of("not.a.token"), None);
    }

    #[test]
    fn picks_the_square_clip() {
        let video = json!({
            "motionDetailSquare": {"video": "https://a/square.m3u8"},
            "motionDetailTall": {"video": "https://a/tall.m3u8"},
            "motionSquareVideo1x1": {"video": "https://a/square.m3u8"},
        });
        assert_eq!(clips(&video), Some(("https://a/square.m3u8".into(), Some("https://a/tall.m3u8".into()))));
        assert_eq!(clips(&json!({"motionDetailSquare": {"video": "http://a/x.m3u8"}})), None);
        assert_eq!(clips(&Value::Null), None);
    }

    #[test]
    fn keeps_the_right_songs() {
        let found = |name: &str, artist: &str, album: &str| json!({"attributes": {"name": name, "artistName": artist, "albumName": album}});
        let want = song("Flowers", "Miley Cyrus", "Endless Summer Vacation");
        assert_eq!(score(&found("Flowers", "Miley Cyrus", "Endless Summer Vacation"), &want), Some(3));
        assert_eq!(score(&found("Flowers", "Miley Cyrus", "Other"), &want), Some(1));
        assert_eq!(score(&found("Flowers", "Someone Else", "Other"), &want), None);
        assert_eq!(score(&found("Flowers", "Miley Cyrus", "Apple Music Essentials"), &want), None);
        assert_eq!(album_id(&json!({"relationships": {"albums": {"data": [{"id": "123"}]}}})).as_deref(), Some("123"));
        assert_eq!(album_id(&json!({"relationships": {"albums": {"data": [{"id": "pl.9"}]}}})), None);
        assert_eq!(
            album_id(&json!({"attributes": {"url": "https://music.apple.com/us/album/name/4567?i=9"}})).as_deref(),
            Some("4567")
        );
        assert_eq!(urlencoding("Miley Cyrus Flowers & ع"), "Miley+Cyrus+Flowers+%26+%D8%B9");
    }

    #[test]
    fn keeps_answers_for_a_while() {
        let dir = std::env::temp_dir().join(format!("telemusic-apple-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        let mut kept = Kept::read(&dir);
        assert!(kept.answer("a|b").is_none());
        kept.remember("a|b", Some(&("https://x/1.m3u8".into(), None)));
        kept.remember("c|d", None);
        kept.write(&dir);
        let kept = Kept::read(&dir);
        assert_eq!(kept.answer("a|b"), Some(Some(("https://x/1.m3u8".into(), None))));
        assert_eq!(kept.answer("c|d"), Some(None));
        let mut old = Kept::read(&dir);
        old.answers.get_mut("a|b").unwrap().0 = now() - HIT_KEPT - 1;
        old.answers.get_mut("c|d").unwrap().0 = now() - MISS_KEPT - 1;
        assert!(old.answer("a|b").is_none() && old.answer("c|d").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Asks Apple for real: cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_apple_clips() {
        let (http, folder) =
            (reqwest::Client::new(), std::env::temp_dir().join(format!("telemusic-apple-live-{}", std::process::id())));
        let mut kept = Kept::read(&folder);
        let jwt = token(&http, &folder, &mut kept).await.unwrap();
        println!(
            "token from the web player: {}, runs out in {} days",
            from_web_player(&jwt),
            (kept.expiry - now()) / 86_400_000
        );
        for (title, artist, album) in [
            ("Flowers", "Miley Cyrus", "Endless Summer Vacation"),
            ("Blinding Lights", "The Weeknd", ""),
            ("ما يحتاج", "نور الزين", ""),
        ] {
            let s = song(title, artist, album);
            println!("{title}: {:?}", find(&http, &folder, &s).await.unwrap());
            // The second time comes from the answers kept on disk.
            println!("   again: {:?}", find(&http, &folder, &s).await.unwrap());
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
