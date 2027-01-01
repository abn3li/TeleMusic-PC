//! YouTube Music: search, Home and pages through its public web API, audio links through yt-dlp.
use crate::{
    account::{self, Session},
    addons,
    db::{NewSong, Song},
    tools,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const VERSION: &str = "1.20261006.10.00";
pub const AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Songs,
    Albums,
    Artists,
    Playlists,
}

impl Kind {
    fn params(self) -> &'static str {
        match self {
            Kind::Songs => "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D",
            Kind::Albums => "EgWKAQIYAWoKEAkQChAFEAMQBA==",
            Kind::Artists => "EgWKAQIgAWoKEAkQChAFEAMQBA==",
            Kind::Playlists => "EgWKAQIoAWoKEAkQChAFEAMQBA==",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Card {
    pub id: String,
    pub params: String,
    pub title: String,
    pub subtitle: String,
    pub art: String,
    pub artist: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub title: String,
    pub songs: Vec<NewSong>,
    pub cards: Vec<Card>,
    /// By a song's or card's id: what to send back when it isn't wanted.
    pub hides: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub title: String,
    pub subtitle: String,
    pub art: String,
    pub songs: Vec<NewSong>,
    pub cards: Vec<Card>,
    /// An artist's page comes in shelves, like Home.
    pub shelves: Vec<Shelf>,
    /// Where each song sits in a playlist, by its key: taking one out needs it.
    pub places: HashMap<String, String>,
    pub saving: Option<Saving>,
}

/// An album or playlist the account can save, or an artist it can subscribe to.
#[derive(Clone, Debug, PartialEq)]
pub struct Saving {
    pub id: String,
    pub artist: bool,
    pub on: bool,
}

/// A mood or genre, with the colour YouTube gives it.
#[derive(Clone, Debug)]
pub struct Mood {
    pub title: String,
    pub params: String,
    pub color: u32,
}

pub const MOOD_PAGE: &str = "FEmusic_moods_and_genres_category";

#[derive(Clone, Debug)]
pub struct AudioLink {
    pub url: String,
    pub agent: String,
    pub size: u64,
    pub expires: u64,
}

impl AudioLink {
    pub fn fresh(&self) -> bool {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) + 600 < self.expires
    }
}

/// Where YouTube Music is. A debug build can be shown a stand-in for it.
fn site() -> String {
    #[cfg(debug_assertions)]
    if let Ok(s) = std::env::var("TELEMUSIC_YOUTUBE") {
        return s;
    }
    "https://music.youtube.com".into()
}

/// What changes a session's short-lived cookies for new ones.
pub fn cookie_changer() -> String {
    #[cfg(debug_assertions)]
    if let Ok(s) = std::env::var("TELEMUSIC_YOUTUBE") {
        return format!("{s}/RotateCookies");
    }
    "https://accounts.youtube.com/RotateCookies".into()
}

fn status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<reqwest::Error>().and_then(|e| e.status()).map(|s| s.as_u16())
}

/// Asked with a session that's over, YouTube answers as to a stranger, and says so.
fn signed_out(v: &Value) -> bool {
    all(&v["responseContext"], "params")
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .any(|p| p["key"] == "logged_in" && p["value"] == "0")
}

/// Asks as the signed-in account, if there is one.
async fn post(http: &reqwest::Client, endpoint: &str, extra: Value) -> Result<Value> {
    account::fresh(http).await;
    let Some(s) = account::current() else { return post_as(http, endpoint, extra, None).await };
    match post_as(http, endpoint, extra.clone(), Some(&s)).await {
        // The session is over. What anyone may see still comes.
        Err(e) if status(&e) == Some(401) => {
            account::ended();
            post_as(http, endpoint, extra, None).await
        }
        Ok(v) if signed_out(&v) => {
            account::ended();
            Ok(v)
        }
        r => r,
    }
}

/// For what only an account can do.
async fn post_mine(http: &reqwest::Client, endpoint: &str, extra: Value) -> Result<Value> {
    account::fresh(http).await;
    let s = account::current().context("Sign in to YouTube Music in Settings first")?;
    let r = post_as(http, endpoint, extra, Some(&s)).await;
    let over = match &r {
        Ok(v) => signed_out(v),
        Err(e) => status(e) == Some(401),
    };
    if over {
        account::ended();
        bail!("YouTube ended the sign-in");
    }
    r
}

async fn post_as(http: &reqwest::Client, endpoint: &str, extra: Value, who: Option<&Session>) -> Result<Value> {
    let mut body =
        json!({"context": {"client": {"clientName": "WEB_REMIX", "clientVersion": VERSION, "hl": "en", "gl": "US"}}});
    if let Some(s) = who.filter(|s| !s.visitor.is_empty()) {
        body["context"]["client"]["visitorData"] = s.visitor.as_str().into();
    }
    for (k, v) in extra.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    let mut request = http
        .post(format!("{}/youtubei/v1/{endpoint}?prettyPrint=false", site()))
        .header("X-YouTube-Client-Name", "67")
        .header("X-YouTube-Client-Version", VERSION)
        .header("User-Agent", AGENT)
        .header("Origin", "https://music.youtube.com")
        .timeout(Duration::from_secs(20))
        .json(&body);
    for (name, value) in who.map(account::headers).unwrap_or_default() {
        request = request.header(name, value);
    }
    let response = request.send().await?;
    let response = response.error_for_status()?;
    let given = account::given(response.headers());
    let answer: Value = response.json().await?;
    if let Some(s) = who.filter(|_| !signed_out(&answer)) {
        account::renew(s, given.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    if who.is_none()
        && let Some(name) = answer["responseContext"]["visitorData"].as_str()
    {
        let mut visitor = VISITOR.lock().unwrap();
        if visitor.is_empty() {
            *visitor = name.to_owned();
        }
    }
    Ok(answer)
}

/// YouTube answers this way for a while when a connection has asked too much.
/// The question never got a real answer, so asking again later makes sense.
pub fn unreached(e: &anyhow::Error) -> bool {
    match status(e) {
        Some(s) => s == 429 || s >= 500,
        None => e.is::<reqwest::Error>(),
    }
}

pub fn turned_away(e: &anyhow::Error) -> bool {
    matches!(status(e), Some(403 | 429))
}

pub async fn search_songs(http: &reqwest::Client, query: &str) -> Result<Vec<NewSong>> {
    let r = post(http, "search", json!({"query": query, "params": Kind::Songs.params()})).await?;
    Ok(songs_in(&r))
}

/// In everyone's order, not the account's: the best match comes first.
pub async fn look_up(http: &reqwest::Client, query: &str) -> Result<Vec<NewSong>> {
    let r = post_as(http, "search", json!({"query": query, "params": Kind::Songs.params()}), None).await?;
    Ok(songs_in(&r))
}

/// The name and picture of the session's account. None: YouTube knows nobody by it.
pub async fn profile(http: &reqwest::Client, s: &Session) -> Result<Option<(String, String)>> {
    match post_as(http, "account/account_menu", json!({}), Some(s)).await {
        Ok(v) => Ok(profile_in(&v)),
        Err(e) if status(&e) == Some(401) => Ok(None),
        Err(e) => Err(e),
    }
}

fn profile_in(v: &Value) -> Option<(String, String)> {
    let header = all(v, "activeAccountHeaderRenderer").into_iter().next()?;
    let name = Some(runs(&header["accountName"])).filter(|n| !n.is_empty())?;
    let photo =
        header["accountPhoto"]["thumbnails"].as_array().and_then(|t| t.last()?["url"].as_str()).unwrap_or_default();
    Some((name, photo.to_owned()))
}

/// What's in the account's library.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// Its liked songs among them.
    pub playlists: Vec<Card>,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
    /// The playlists songs can be put in: id and title.
    pub editable: Vec<(String, String)>,
}

pub async fn library(http: &reqwest::Client) -> Result<Library> {
    let (playlists, albums, artists, editable) = tokio::join!(
        kept(http, "FEmusic_liked_playlists"),
        kept(http, "FEmusic_liked_albums"),
        kept(http, "FEmusic_library_corpus_artists"),
        editable(http)
    );
    let mut playlists = playlists?;
    // Not podcasts' "Episodes for Later", nor the "New playlist" button, which opens nothing.
    playlists.retain(|c| c.id.starts_with("VL") && c.id != "VLSE");
    Ok(Library {
        playlists,
        albums: albums.unwrap_or_default(),
        artists: artists.unwrap_or_default(),
        editable: editable.unwrap_or_default(),
    })
}

async fn editable(http: &reqwest::Client) -> Result<Vec<(String, String)>> {
    // YouTube wants a song to ask about; which one makes no difference to the list.
    let r = post_mine(
        http,
        "playlist/get_add_to_playlist",
        json!({"videoIds": ["dQw4w9WgXcQ"], "excludeWatchLater": true}),
    )
    .await?;
    Ok(editable_in(&r))
}

fn editable_in(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for o in all(v, "playlistAddToOptionRenderer") {
        let id = o["playlistId"].as_str().unwrap_or_default();
        let title = o["title"]["simpleText"].as_str().map_or_else(|| runs(&o["title"]), str::to_owned);
        if !["", "LM", "LL", "WL", "SE"].contains(&id) && !title.is_empty() && !out.iter().any(|x| x.0 == id) {
            out.push((id.to_owned(), title));
        }
    }
    out
}

async fn edit(http: &reqwest::Client, playlist: &str, actions: Vec<Value>) -> Result<()> {
    let r = post_mine(http, "browse/edit_playlist", json!({"playlistId": playlist, "actions": actions})).await?;
    if r["status"] != "STATUS_SUCCEEDED" {
        bail!("YouTube didn't change the playlist");
    }
    Ok(())
}

pub async fn playlist_add(http: &reqwest::Client, playlist: &str, videos: &[String]) -> Result<()> {
    edit(
        http,
        playlist,
        videos
            .iter()
            .map(|v| json!({"action": "ACTION_ADD_VIDEO", "addedVideoId": v, "dedupeOption": "DEDUPE_OPTION_SKIP"}))
            .collect(),
    )
    .await
}

pub async fn playlist_take_out(http: &reqwest::Client, playlist: &str, video: &str, place: &str) -> Result<()> {
    edit(http, playlist, vec![json!({"action": "ACTION_REMOVE_VIDEO", "removedVideoId": video, "setVideoId": place})])
        .await
}

pub async fn playlist_rename(http: &reqwest::Client, playlist: &str, title: &str) -> Result<()> {
    edit(http, playlist, vec![json!({"action": "ACTION_SET_PLAYLIST_NAME", "playlistName": title})]).await
}

/// A new playlist on the account, PRIVATE, UNLISTED or PUBLIC. Gives its id.
pub async fn playlist_create(http: &reqwest::Client, title: &str, videos: &[String], privacy: &str) -> Result<String> {
    let mut ask = json!({"title": title, "privacyStatus": privacy});
    if !videos.is_empty() {
        ask["videoIds"] = videos.into();
    }
    let r = post_mine(http, "playlist/create", ask).await?;
    r["playlistId"].as_str().filter(|i| !i.is_empty()).map(str::to_owned).context("YouTube didn't create the playlist")
}

pub async fn playlist_delete(http: &reqwest::Client, playlist: &str) -> Result<()> {
    taken(post_mine(http, "playlist/delete", json!({"playlistId": playlist})).await?)
}

/// Saves an album or playlist in the account's library, or follows an artist; or undoes it.
pub async fn save(http: &reqwest::Client, s: &Saving, on: bool) -> Result<()> {
    let r = if s.artist {
        post_mine(
            http,
            if on { "subscription/subscribe" } else { "subscription/unsubscribe" },
            json!({"channelIds": [s.id]}),
        )
        .await
    } else {
        post_mine(http, if on { "like/like" } else { "like/removelike" }, json!({"target": {"playlistId": s.id}})).await
    };
    taken(r?)
}

fn taken(r: Value) -> Result<()> {
    if !r["error"].is_null() {
        bail!("YouTube didn't take it");
    }
    Ok(())
}

/// The website's own request for a song, whose answer says where listening is reported.
pub async fn player(http: &reqwest::Client, s: &Session, video: &str, stamp: Option<u64>) -> Result<Value> {
    let mut about =
        json!({"html5Preference": "HTML5_PREF_WANTS", "referer": format!("https://music.youtube.com/watch?v={video}")});
    if let Some(n) = stamp {
        about["signatureTimestamp"] = n.into();
    }
    post_as(http, "player", json!({"videoId": video, "contentCheckOk": true, "racyCheckOk": true, "playbackContext": {"contentPlaybackContext": about}}), Some(s)).await
}

async fn kept(http: &reqwest::Client, id: &str) -> Result<Vec<Card>> {
    let mut r = post_mine(http, "browse", json!({"browseId": id})).await?;
    let mut out: Vec<Card> = vec![];
    for _ in 0..10 {
        out.extend(all(&r, "musicTwoRowItemRenderer").into_iter().filter_map(tile_card));
        out.extend(all(&r, "musicResponsiveListItemRenderer").into_iter().filter_map(row_card));
        let Some(token) = continuation(&r) else { break };
        match post_mine(http, "browse", json!({"continuation": token})).await {
            Ok(next) => r = next,
            Err(_) => break,
        }
    }
    Ok(out)
}

/// Every song the account likes, the last liked first. All of them or none: a part would look like likes taken back.
pub async fn liked(http: &reqwest::Client) -> Result<Vec<NewSong>> {
    let mut r = post_mine(http, "browse", json!({"browseId": "VLLM"})).await?;
    if page_of(&r).title.is_empty() {
        bail!("YouTube didn't show the liked songs");
    }
    let (mut out, mut seen) = (vec![], HashSet::new());
    for _ in 0..100 {
        let before = seen.len();
        out.extend(songs_in(&r).into_iter().filter(|s| seen.insert(s.key.clone())));
        let Some(token) = continuation(&r).filter(|_| seen.len() > before) else { break };
        r = post_mine(http, "browse", json!({"continuation": token})).await?;
    }
    Ok(out)
}

/// Likes the song on YouTube, or takes the like back.
pub async fn rate(http: &reqwest::Client, video: &str, liked: bool) -> Result<()> {
    taken(
        post_mine(http, if liked { "like/like" } else { "like/removelike" }, json!({"target": {"videoId": video}}))
            .await?,
    )
}

pub async fn search_cards(http: &reqwest::Client, query: &str, kind: Kind) -> Result<Vec<Card>> {
    let r = post(http, "search", json!({"query": query, "params": kind.params()})).await?;
    Ok(all(&r, "musicResponsiveListItemRenderer").into_iter().filter_map(row_card).collect())
}

/// Home as YouTube Music lays it out, with songs first and new releases right after them.
pub async fn home(http: &reqwest::Client) -> Result<Vec<Shelf>> {
    let (home, new) = tokio::join!(home_feed(http), post(http, "browse", json!({"browseId": NEW_RELEASES})));
    let new = new.ok().and_then(|v| new_releases(&v, "New releases"));
    Ok(arranged(home?, new))
}

fn arranged(mut shelves: Vec<Shelf>, new: Option<Shelf>) -> Vec<Shelf> {
    let songs = shelves.iter().position(|s| s.cards.is_empty());
    if let Some(at) = songs {
        shelves[..=at].rotate_right(1);
    }
    // An account's Home can have the shelf already.
    let own = shelves.iter().position(|s| s.title.eq_ignore_ascii_case("New releases"));
    let new = own.map(|at| shelves.remove(at)).or(new);
    if let Some(new) = new {
        let after = usize::from(shelves.first().is_some_and(|s| s.cards.is_empty()));
        shelves.insert(after, new);
    }
    shelves
}

const NEW_RELEASES: &str = "FEmusic_new_releases_albums";

fn new_releases(v: &Value, title: &str) -> Option<Shelf> {
    let cards: Vec<Card> = all(v, "musicTwoRowItemRenderer").into_iter().filter_map(tile_card).take(30).collect();
    (!cards.is_empty()).then(|| Shelf { title: title.into(), cards, ..Shelf::default() })
}

async fn home_feed(http: &reqwest::Client) -> Result<Vec<Shelf>> {
    let mut r = post(http, "browse", json!({"browseId": "FEmusic_home"})).await?;
    let mut shelves = shelves_in(&r);
    // Signed out, the first page is short; the next ones carry the rest.
    for _ in 0..3 {
        let Some(token) = continuation(&r) else { break };
        match post(http, "browse", json!({"continuation": token})).await {
            Ok(next) => r = next,
            Err(_) => break,
        }
        shelves.extend(shelves_in(&r));
    }
    Ok(shelves)
}

/// (heading, moods) as YouTube groups them: moods, then genres.
pub async fn moods(http: &reqwest::Client) -> Result<Vec<(String, Vec<Mood>)>> {
    Ok(moods_in(&post(http, "browse", json!({"browseId": "FEmusic_moods_and_genres"})).await?))
}

fn moods_in(v: &Value) -> Vec<(String, Vec<Mood>)> {
    let groups = all(v, "gridRenderer").into_iter().map(|g| {
        let moods = all(&g["items"], "musicNavigationButtonRenderer").into_iter().filter_map(|m| {
            Some(Mood {
                title: Some(runs(&m["buttonText"])).filter(|t| !t.is_empty())?,
                params: m["clickCommand"]["browseEndpoint"]["params"].as_str()?.to_owned(),
                color: m["solid"]["leftStripeColor"].as_u64().unwrap_or(0xFFE64366) as u32,
            })
        });
        (runs(&g["header"]["gridHeaderRenderer"]["title"]), moods.collect::<Vec<_>>())
    });
    groups.filter(|g| !g.1.is_empty()).collect()
}

/// New albums, then what the charts hold.
pub async fn discover(http: &reqwest::Client) -> Result<Vec<Shelf>> {
    let ask = |id: &'static str| post(http, "browse", json!({"browseId": id}));
    let (new, charts) = tokio::join!(ask(NEW_RELEASES), ask("FEmusic_charts"));
    if let (Err(e), Err(_)) = (&new, &charts) {
        bail!("{e}");
    }
    let mut out = vec![];
    if let Ok(v) = new {
        out.extend(new_releases(&v, "New albums and singles"));
    }
    if let Ok(v) = charts {
        for mut s in shelves_in(&v) {
            // Artists in the charts come as rows, not tiles.
            if s.cards.is_empty() && s.songs.is_empty() {
                continue;
            }
            s.songs.truncate(40);
            out.push(s);
        }
    }
    Ok(out)
}

/// One song by its id.
pub async fn song(http: &reqwest::Client, video: &str) -> Result<NewSong> {
    // Its own radio opens with it.
    radio(http, video).await?.into_iter().find(|s| s.key == video).context("this song isn't on YouTube Music")
}

/// What a YouTube id holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Version {
    /// The song itself.
    Song,
    /// A video, whose song is there under this id, this many seconds long.
    Of(String, i64),
    /// A video without one.
    Alone,
}

/// Whether the song is a music video, and which song it's the video of: as YouTube Music pairs
/// them for an account, or else by a search.
pub async fn version(http: &reqwest::Client, song: &Song) -> Result<Version> {
    let ask = json!({"videoId": song.key, "playlistId": format!("RDAMVM{}", song.key), "isAudioOnly": true});
    let words = format!("{} {}", song.title, song.artist);
    let search = look_up(http, &words);
    tokio::pin!(search);
    let next = post(http, "next", ask);
    tokio::pin!(next);
    // Both at once; the search isn't waited for when it isn't needed.
    let (next, found) = tokio::select! {
        n = &mut next => (n?, None),
        s = &mut search => (next.await?, Some(s)),
    };
    match version_in(&next, &song.key).context("YouTube didn't say what this is")? {
        Version::Alone => {}
        v => return Ok(v),
    }
    let found = match found {
        Some(f) => f?,
        None => search.await?,
    };
    Ok(song_among(song, &found).map_or(Version::Alone, |s| Version::Of(s.key.clone(), s.duration)))
}

/// None when the answer isn't about this video.
fn version_in(next: &Value, video: &str) -> Option<Version> {
    let id = |r: &Value| r["videoId"].as_str().unwrap_or_default().to_owned();
    let kind = |r: &Value| {
        let config = &r["navigationEndpoint"]["watchEndpoint"]["watchEndpointMusicSupportedConfigs"];
        config["watchEndpointMusicConfig"]["musicVideoType"].as_str().unwrap_or_default().to_owned()
    };
    const SONG: &str = "MUSIC_VIDEO_TYPE_ATV";
    for pair in all(next, "playlistPanelVideoWrapperRenderer") {
        let first = &pair["primaryRenderer"]["playlistPanelVideoRenderer"];
        for other in pair["counterpart"].as_array().into_iter().flatten() {
            let other = &other["counterpartRenderer"]["playlistPanelVideoRenderer"];
            for (a, b) in [(first, other), (other, first)] {
                if id(a) == video && kind(b) == SONG && !id(b).is_empty() && id(b) != video {
                    return Some(Version::Of(id(b), seconds(&runs(&b["lengthText"]))));
                }
            }
        }
    }
    let own = all(next, "playlistPanelVideoRenderer").into_iter().find(|r| id(r) == video)?;
    let kind = kind(own);
    Some(if kind.is_empty() || kind == SONG { Version::Song } else { Version::Alone })
}

/// The song a video is of: the one of the same name whose length is nearest, as a video can also
/// be cut short. Under someone else's name it has to be as long, too.
fn song_among<'a>(video: &Song, found: &'a [NewSong]) -> Option<&'a NewSong> {
    let apart = |s: &NewSong| if video.duration > 0 { (s.duration - video.duration).abs() } else { 0 };
    let others = || found.iter().filter(|s| s.key != video.key && s.duration > 0);
    let named = |s: &&NewSong| addons::same_song(&video.title, &video.artist, &s.title, &s.artist);
    others().filter(named).min_by_key(|s| apart(s)).or_else(|| {
        let names = addons::uploaded(video);
        let fits = |s: &NewSong| names.iter().any(|(t, a)| addons::same_song(t, a, &s.title, &s.artist));
        others().find(|s| video.duration > 0 && apart(s) <= 5 && fits(s))
    })
}

/// Songs that go well after this one.
pub async fn radio(http: &reqwest::Client, video: &str) -> Result<Vec<NewSong>> {
    let r = post(http, "next", json!({"videoId": video, "playlistId": format!("RDAMVM{video}"), "isAudioOnly": true}))
        .await?;
    let songs = all(&r, "playlistPanelVideoRenderer").into_iter().filter_map(|p| {
        let by = runs(&p["longBylineText"]);
        Some(NewSong {
            key: p["videoId"].as_str()?.to_owned(),
            title: Some(runs(&p["title"])).filter(|t| !t.is_empty())?,
            artist: by.split(" • ").next().unwrap_or_default().trim().to_owned(),
            album: album_in(&p["longBylineText"]),
            duration: seconds(&runs(&p["lengthText"])),
            art: art(&p["thumbnail"]),
            ..Default::default()
        })
    });
    Ok(songs.collect())
}

/// The words on the song's Lyrics tab, if it has one.
pub async fn lyrics(http: &reqwest::Client, video: &str) -> Result<Option<String>> {
    let r = post_as(http, "next", json!({"videoId": video, "isAudioOnly": true}), None).await?;
    let Some(tab) = all(&r, "browseId").into_iter().filter_map(Value::as_str).find(|id| id.starts_with("MPLY")) else {
        return Ok(None);
    };
    let r = post_as(http, "browse", json!({"browseId": tab}), None).await?;
    let text = all(&r, "musicDescriptionShelfRenderer").first().map(|s| runs(&s["description"]).trim().to_owned());
    Ok(text.filter(|t| !t.is_empty()))
}

/// The name of an album linked anywhere in these texts.
fn album_in(v: &Value) -> String {
    let link = all(v, "runs").into_iter().filter_map(Value::as_array).flatten();
    let album = link
        .filter(|r| page_type(&r["navigationEndpoint"]["browseEndpoint"]).contains("ALBUM"))
        .find_map(|r| r["text"].as_str());
    album.unwrap_or_default().to_owned()
}

pub async fn page(http: &reqwest::Client, id: &str, params: &str) -> Result<Page> {
    let mut request = json!({"browseId": id});
    if !params.is_empty() {
        request["params"] = params.into();
    }
    let mut r = post(http, "browse", request).await?;
    let mut page = page_of(&r);
    if id.starts_with("VL") {
        for _ in 0..20 {
            let Some(token) = continuation(&r) else { break };
            match post(http, "browse", json!({"continuation": token})).await {
                Ok(next) => r = next,
                Err(_) => break,
            }
            let more = songs_in(&r);
            page.places.extend(places_in(&r));
            let before = page.songs.len();
            for s in more {
                if !page.songs.iter().any(|x| x.key == s.key) {
                    page.songs.push(s);
                }
            }
            if page.songs.len() == before {
                break;
            }
        }
    }
    Ok(page)
}

/// How good songs should sound: the name shown, and the highest bitrate taken.
pub const QUALITIES: [(&str, u64); 3] = [("Low", 80_000), ("Normal", 200_000), ("High", u64::MAX)];
static QUALITY: AtomicUsize = AtomicUsize::new(1);
/// The account has no better sound to give, so asking as it would only take longer.
static NOTHING_BETTER: AtomicBool = AtomicBool::new(false);

pub fn set_quality(name: &str) {
    QUALITY.store(QUALITIES.iter().position(|q| q.0 == name).unwrap_or(1), Relaxed);
    NOTHING_BETTER.store(false, Relaxed);
}

/// Another account may have what the last one hadn't.
pub fn look_for_better() {
    NOTHING_BETTER.store(false, Relaxed);
}

pub fn quality() -> (&'static str, u64) {
    QUALITIES[QUALITY.load(Relaxed)]
}

/// 256 kbps is given to Premium accounts only, and only yt-dlp can ask as one.
async fn best_of_account(http: &reqwest::Client, video: &str) -> Option<AudioLink> {
    if quality().0 != "High" || NOTHING_BETTER.load(Relaxed) {
        return None;
    }
    account::fresh(http).await;
    let cookies = account::CookieFile::new(&account::current()?).ok()?;
    let exe = tools::yt_dlp(http).await.ok()?;
    let js = tools::quickjs(http).await.ok();
    let link = find_audio(&exe, video, Some(&cookies.0), js.as_deref()).await.ok()?;
    if !link.url.contains("itag=141") {
        NOTHING_BETTER.store(true, Relaxed);
    }
    Some(link)
}

/// The song's AAC audio link: YouTube's Opus can't be decoded here, and every song has AAC.
pub async fn audio_link(http: &reqwest::Client, video: &str) -> Result<AudioLink> {
    if !video.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("Bad video id");
    }
    if let Some(link) = best_of_account(http, video).await {
        return Ok(link);
    }
    match ask_for_audio(http, video).await {
        Ok(link) => Ok(link),
        Err(e) => {
            if cfg!(debug_assertions) {
                println!("{video}: asking yt-dlp, {e:#}");
            }
            audio_link_slow(http, video).await
        }
    }
}

/// Who YouTube takes this app for when it isn't signed in: a name it gives out with any answer.
static VISITOR: Mutex<String> = Mutex::new(String::new());

/// The way yt-dlp asks too, without starting it: half a second in place of several.
async fn ask_for_audio(http: &reqwest::Client, video: &str) -> Result<AudioLink> {
    const AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
    let site = site().replace("//music.", "//www.");
    for _ in 0..2 {
        let visitor = VISITOR.lock().unwrap().clone();
        let mut client = json!({
            "clientName": "VISIONOS", "clientVersion": "1.02", "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
            "osName": "visionOS", "osVersion": "26.5.23O471", "userAgent": AGENT, "hl": "en", "gl": "US",
        });
        if !visitor.is_empty() {
            client["visitorData"] = visitor.as_str().into();
        }
        let request = http
            .post(format!("{site}/youtubei/v1/player?prettyPrint=false"))
            .header("X-YouTube-Client-Name", "101")
            .header("X-YouTube-Client-Version", "1.02")
            .header("User-Agent", AGENT)
            .header("Origin", &site)
            .timeout(Duration::from_secs(8))
            .json(
                &json!({"context": {"client": client}, "videoId": video, "contentCheckOk": true, "racyCheckOk": true}),
            );
        let r: Value = request.send().await?.error_for_status()?.json().await?;
        match audio_in(&r, video, quality().1) {
            Ok((url, size)) => {
                return link_of(&json!({"url": url, "filesize": size, "http_headers": {"User-Agent": AGENT}}));
            }
            Err(e) => {
                // The first time there's no name yet, and an old one wears out. The answer has a new one.
                let new = r["responseContext"]["visitorData"].as_str().unwrap_or_default();
                if r["playabilityStatus"]["status"] != "LOGIN_REQUIRED" || new.is_empty() || new == visitor {
                    return Err(e);
                }
                *VISITOR.lock().unwrap() = new.to_owned();
            }
        }
    }
    bail!("YouTube wants a sign-in")
}

/// The best AAC in a player answer that isn't over the wanted bitrate: its link and size.
fn audio_in(r: &Value, video: &str, most: u64) -> Result<(String, u64)> {
    let status = &r["playabilityStatus"];
    if status["status"] != "OK" {
        bail!("{}", status["reason"].as_str().unwrap_or("YouTube refused this song"));
    }
    if r["videoDetails"]["videoId"].as_str().is_some_and(|v| v != video) {
        bail!("YouTube answered with another song");
    }
    r["streamingData"]["adaptiveFormats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4") && m.contains("mp4a")))
        // Dubbed videos have a track for each language.
        .filter(|f| f["audioTrack"].is_null() || f["audioTrack"]["audioIsDefault"] == true)
        .filter_map(|f| Some((f["bitrate"].as_u64()?, f["url"].as_str()?, f["contentLength"].as_str()?.parse().ok()?)))
        // When all are over it, the smallest.
        .max_by_key(|f| if f.0 <= most { (true, f.0) } else { (false, u64::MAX - f.0) })
        .map(|f| (f.1.to_owned(), f.2))
        .context("YouTube gave no audio link")
}

/// Through yt-dlp: for songs only an account gets, and for when YouTube has changed.
pub async fn audio_link_slow(http: &reqwest::Client, video: &str) -> Result<AudioLink> {
    let exe = tools::yt_dlp(http).await?;
    let first = match find_audio(&exe, video, None, None).await {
        Err(e) if !gone(&e.to_string()) => e,
        r => return r,
    };
    // Some songs are only given to an account: then it's asked again as that.
    account::fresh(http).await;
    let session = account::current().filter(|_| needs_account(&first.to_string()));
    if session.is_none() && needs_account(&first.to_string()) {
        return Err(first);
    }
    // The slow way: YouTube's own scripts are run too, and with the newest yt-dlp.
    tools::newer(http).await;
    let cookies = session.map(|s| account::CookieFile::new(&s)).transpose()?;
    let js = tools::quickjs(http).await.ok();
    find_audio(&exe, video, cookies.as_ref().map(|c| c.0.as_path()), js.as_deref()).await
}

/// Nothing asked another way brings these back.
fn gone(error: &str) -> bool {
    let e = error.to_lowercase();
    [
        "video unavailable",
        "has been removed",
        "no longer available",
        "terminated",
        "in your country",
        "too long to answer",
    ]
    .iter()
    .any(|w| e.contains(w))
}

fn needs_account(error: &str) -> bool {
    let e = error.to_lowercase();
    ["sign in", "private video", "members", "premium", "log in", "login"].iter().any(|w| e.contains(w))
}

async fn find_audio(exe: &Path, video: &str, cookies: Option<&Path>, js: Option<&Path>) -> Result<AudioLink> {
    let mut command = tokio::process::Command::new(exe);
    // Settings of the user's own yt-dlp could have it do other things as well.
    command.arg("--ignore-config");
    if let Some(file) = cookies.filter(|_| tools::is_own(exe)) {
        command.arg("--cookies").arg(file);
    }
    if let Some(js) = js {
        let mut runtime = std::ffi::OsString::from("quickjs:");
        runtime.push(js);
        command.arg("--js-runtimes").arg(runtime);
    }
    let best = "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]";
    let formats = match quality().1 {
        u64::MAX => best.to_owned(),
        most => format!("bestaudio[ext=m4a][abr<{}]/{best}", most / 1000),
    };
    command
        .args(["--no-warnings", "--no-playlist", "-f", &formats, "-j", "--"])
        .arg(format!("https://music.youtube.com/watch?v={video}"))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // no console window
    let output = tokio::time::timeout(Duration::from_secs(45), command.output())
        .await
        .context("YouTube took too long to answer")?
        .context("yt-dlp couldn't be started")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let line = error.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("YouTube refused this song");
        bail!("{}", line.trim_start_matches("ERROR: "));
    }
    link_of(&serde_json::from_slice(&output.stdout)?)
}

fn link_of(info: &Value) -> Result<AudioLink> {
    let url = info["url"].as_str().context("YouTube gave no audio link")?.to_owned();
    let expires =
        url.split(['?', '&']).find_map(|p| p.strip_prefix("expire=")).and_then(|v| v.parse().ok()).unwrap_or(0);
    Ok(AudioLink {
        agent: info["http_headers"]["User-Agent"].as_str().unwrap_or(AGENT).to_owned(),
        size: info["filesize"].as_u64().unwrap_or(0),
        expires,
        url,
    })
}

// ---- Reading YouTube's answers. Anything unexpected is skipped, never an error. ----

fn all<'a>(root: &'a Value, name: &str) -> Vec<&'a Value> {
    fn walk<'a>(v: &'a Value, name: &str, out: &mut Vec<&'a Value>) {
        match v {
            Value::Object(o) => {
                for (k, v) in o {
                    if k == name {
                        out.push(v);
                    }
                    walk(v, name, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, name, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    walk(root, name, &mut out);
    out
}

fn runs(v: &Value) -> String {
    v["runs"].as_array().into_iter().flatten().filter_map(|r| r["text"].as_str()).collect()
}

fn art(v: &Value) -> String {
    let url = all(v, "thumbnails").first().and_then(|t| t.as_array()?.last()?["url"].as_str()).unwrap_or_default();
    // Google's covers come in any size asked for: "...=w120-h120-l90-rj".
    match url.rsplit_once("=w") {
        Some((base, _)) if url.contains("googleusercontent") || url.contains("ggpht") => {
            format!("{base}=w544-h544-l90-rj")
        }
        _ => url.to_owned(),
    }
}

fn seconds(text: &str) -> i64 {
    let parts: Option<Vec<i64>> = text.trim().split(':').map(|p| p.parse().ok()).collect();
    match parts.as_deref() {
        Some([m, s]) => m * 60 + s,
        Some([h, m, s]) => h * 3600 + m * 60 + s,
        _ => 0,
    }
}

fn column(row: &Value, i: usize) -> String {
    runs(&row["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"])
}

fn row_song(row: &Value) -> Option<NewSong> {
    let play = &row["overlay"]["musicItemThumbnailOverlayRenderer"]["content"]["musicPlayButtonRenderer"]["playNavigationEndpoint"];
    let video = play["watchEndpoint"]["videoId"]
        .as_str()
        .or(row["playlistItemData"]["videoId"].as_str())
        .or(row["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str())?;
    let title = column(row, 0);
    if title.is_empty() {
        return None;
    }
    let line = column(row, 1);
    let fixed = runs(&row["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]);
    let duration = std::iter::once(fixed.as_str()).chain(line.split(" • ")).map(seconds).find(|s| *s > 0).unwrap_or(0);
    // An album linked in any column: on search rows it's in the byline, in playlists its own column.
    Some(NewSong {
        key: video.to_owned(),
        title,
        artist: line.split(" • ").next().unwrap_or_default().trim().to_owned(),
        album: album_in(&row["flexColumns"]),
        duration,
        art: art(&row["thumbnail"]),
        ..Default::default()
    })
}

fn songs_in(v: &Value) -> Vec<NewSong> {
    let mut out: Vec<NewSong> = vec![];
    for s in all(v, "musicResponsiveListItemRenderer").into_iter().filter_map(row_song) {
        if !out.iter().any(|x| x.key == s.key) {
            out.push(s);
        }
    }
    out
}

fn page_type(endpoint: &Value) -> &str {
    endpoint["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"]
        .as_str()
        .unwrap_or_default()
}

fn card(endpoint: &Value, title: String, subtitle: String, picture: &Value) -> Option<Card> {
    let kind = page_type(endpoint);
    if title.is_empty() || !["ARTIST", "ALBUM", "PLAYLIST"].iter().any(|k| kind.contains(k)) {
        return None;
    }
    Some(Card {
        id: endpoint["browseId"].as_str()?.to_owned(),
        params: endpoint["params"].as_str().unwrap_or_default().to_owned(),
        title,
        subtitle,
        art: art(picture),
        artist: kind.contains("ARTIST"),
    })
}

fn row_card(row: &Value) -> Option<Card> {
    card(&row["navigationEndpoint"]["browseEndpoint"], column(row, 0), column(row, 1), &row["thumbnail"])
}

fn tile_card(tile: &Value) -> Option<Card> {
    card(
        &tile["navigationEndpoint"]["browseEndpoint"],
        runs(&tile["title"]),
        runs(&tile["subtitle"]),
        &tile["thumbnailRenderer"],
    )
}

fn tile_song(tile: &Value) -> Option<NewSong> {
    let subtitle = runs(&tile["subtitle"]);
    Some(NewSong {
        key: tile["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str()?.to_owned(),
        title: Some(runs(&tile["title"])).filter(|t| !t.is_empty())?,
        artist: subtitle
            .split(" • ")
            .find(|p| !["Song", "Video", "Episode"].contains(&p.trim()))
            .unwrap_or_default()
            .trim()
            .to_owned(),
        art: art(&tile["thumbnailRenderer"]),
        ..Default::default()
    })
}

/// The key behind "Not interested" in an item's own menu.
fn unwanted(item: &Value) -> Option<String> {
    let menu = item["menu"]["menuRenderer"]["items"].as_array()?;
    let choice =
        menu.iter().map(|i| &i["menuServiceItemRenderer"]).find(|i| i["icon"]["iconType"] == "NOT_INTERESTED")?;
    Some(choice["serviceEndpoint"]["feedbackEndpoint"]["feedbackToken"].as_str()?.to_owned())
}

/// Tells the account's Home that an item isn't wanted.
pub async fn not_interested(http: &reqwest::Client, key: &str) -> Result<()> {
    let r = post_mine(http, "feedback", json!({"feedbackTokens": [key]})).await?;
    if r["feedbackResponses"][0]["isProcessed"] != true {
        bail!("YouTube didn't take it");
    }
    Ok(())
}

fn shelves_in(v: &Value) -> Vec<Shelf> {
    all(v, "musicCarouselShelfRenderer")
        .into_iter()
        .map(|s| {
            let tiles = all(&s["contents"], "musicTwoRowItemRenderer");
            let mut songs = songs_in(&s["contents"]);
            songs.extend(tiles.iter().filter_map(|t| tile_song(t)));
            let rows = all(&s["contents"], "musicResponsiveListItemRenderer");
            let of_rows = rows.iter().filter_map(|r| Some((row_song(r)?.key, unwanted(r)?)));
            let of_tiles = tiles.iter().filter_map(|t| {
                let id = tile_song(t).map(|s| s.key).or_else(|| Some(tile_card(t)?.id))?;
                Some((id, unwanted(t)?))
            });
            let hides = of_rows.chain(of_tiles).collect();
            Shelf {
                title: runs(&s["header"]["musicCarouselShelfBasicHeaderRenderer"]["title"]),
                songs,
                cards: tiles.iter().filter_map(|t| tile_card(t)).collect(),
                hides,
            }
        })
        .filter(|s| !s.title.is_empty() && (!s.songs.is_empty() || !s.cards.is_empty()))
        .collect()
}

fn places_in(v: &Value) -> HashMap<String, String> {
    let rows = all(v, "musicResponsiveListItemRenderer").into_iter().map(|r| &r["playlistItemData"]);
    rows.filter_map(|d| Some((d["videoId"].as_str()?.to_owned(), d["playlistSetVideoId"].as_str()?.to_owned())))
        .collect()
}

/// What the page's own Save or Subscribe button stands for.
fn saving_in(header: &Value) -> Option<Saving> {
    if let Some(b) = all(header, "subscribeButtonRenderer").first() {
        return Some(Saving { id: b["channelId"].as_str()?.to_owned(), artist: true, on: b["subscribed"] == true });
    }
    all(header, "toggleButtonRenderer").into_iter().find_map(|b| {
        let like = all(b, "likeEndpoint");
        let id = like.iter().find_map(|l| l["target"]["playlistId"].as_str())?;
        Some(Saving { id: id.to_owned(), artist: false, on: b["isToggled"] == true })
    })
}

fn page_of(v: &Value) -> Page {
    let header = [
        "musicResponsiveHeaderRenderer",
        "musicImmersiveHeaderRenderer",
        "musicVisualHeaderRenderer",
        "musicDetailHeaderRenderer",
        "musicHeaderRenderer",
    ]
    .iter()
    .find_map(|n| all(v, n).into_iter().next())
    .unwrap_or(&Value::Null);
    let by = runs(&header["straplineTextOne"]);
    let is_album =
        runs(&header["subtitle"]).split(" • ").next().is_some_and(|k| ["Album", "Single", "EP"].contains(&k.trim()));
    let mut page = Page {
        title: runs(&header["title"]),
        subtitle: if by.is_empty() { runs(&header["subtitle"]) } else { by.clone() },
        art: art(&header["thumbnail"]),
        songs: songs_in(v),
        cards: all(v, "musicTwoRowItemRenderer").into_iter().filter_map(tile_card).collect(),
        shelves: vec![],
        places: places_in(v),
        saving: saving_in(header),
    };
    if !all(v, "musicImmersiveHeaderRenderer").is_empty() {
        page.shelves = shelves_in(v);
        // Their top songs sit in a plain shelf above the rows of tiles.
        let top: Vec<NewSong> = all(v, "musicShelfRenderer").into_iter().flat_map(songs_in).collect();
        if !top.is_empty() {
            page.songs = top.clone();
            page.shelves
                .insert(0, Shelf { title: "Top songs".into(), songs: top, cards: vec![], hides: HashMap::new() });
        }
        page.subtitle = runs(&header["monthlyListenerCount"]);
    }
    // An album's rows leave the artist and cover to its header; their second column is a play count.
    if is_album {
        for s in &mut page.songs {
            if !by.is_empty() && (s.artist.is_empty() || s.artist.ends_with(" plays")) {
                s.artist = by.clone();
            }
            s.album = page.title.clone();
            if s.art.is_empty() {
                s.art = page.art.clone();
            }
        }
    }
    page
}

fn continuation(v: &Value) -> Option<String> {
    all(v, "nextContinuationData")
        .first()
        .and_then(|c| c["continuation"].as_str())
        .or_else(|| all(v, "continuationCommand").first().and_then(|c| c["token"].as_str()))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_song(title: &str, artist: &str, duration: i64) -> Song {
        Song {
            id: 7,
            source: crate::db::Source::YouTube,
            key: "vid".into(),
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

    #[test]
    fn a_video_gives_way_to_its_song() {
        let row = |id: &str, kind: &str| {
            json!({"playlistPanelVideoRenderer": {"videoId": id, "lengthText": {"runs": [{"text": "3:39"}]},
                "navigationEndpoint": {"watchEndpoint": {"watchEndpointMusicSupportedConfigs":
                    {"watchEndpointMusicConfig": {"musicVideoType": format!("MUSIC_VIDEO_TYPE_{kind}")}}}}}})
        };
        let paired = json!({"playlistPanelVideoWrapperRenderer":
            {"primaryRenderer": row("vid", "OMV"), "counterpart": [{"counterpartRenderer": row("song", "ATV")}]}});
        let of = Version::Of("song".into(), 219);
        assert_eq!(version_in(&paired, "vid"), Some(of));
        assert_eq!(version_in(&paired, "song"), Some(Version::Song));
        assert_eq!(version_in(&row("vid", "UGC"), "vid"), Some(Version::Alone));
        assert_eq!(version_in(&row("vid", "ATV"), "vid"), Some(Version::Song));
        assert_eq!(version_in(&row("else", "ATV"), "vid"), None);

        let found = |title: &str, artist: &str, duration: i64| {
            vec![NewSong {
                key: "s".into(),
                title: title.into(),
                artist: artist.into(),
                duration,
                ..Default::default()
            }]
        };
        let is = |v: &Song, f: Vec<NewSong>| song_among(v, &f).is_some();
        let bodies = a_song("Bodies (Official HD Music Video)", "Drowning Pool", 210);
        assert!(is(&bodies, found("Bodies", "Drowning Pool", 202)));
        assert!(!is(&bodies, found("Bodies (Live)", "Drowning Pool", 202)));
        assert!(is(&a_song("Afterlife", "Avenged Sevenfold", 243), found("Afterlife", "Avenged Sevenfold", 352)));
        let wild = a_song("Steppenwolf - Born To Be Wild", "Max", 211);
        assert!(is(&wild, found("Born to Be Wild", "Steppenwolf", 211)));
        assert!(!is(&wild, found("Born to Be Wild", "Steppenwolf", 180)));
    }

    #[tokio::test]
    #[ignore]
    async fn live_video_and_song() {
        let http = reqwest::Client::new();
        let mut video = a_song("Never Gonna Give You Up", "Rick Astley", 214);
        video.key = "dQw4w9WgXcQ".into();
        let v = version(&http, &video).await.unwrap();
        let Version::Of(key, seconds) = v else { panic!("{v:?}") };
        assert!(seconds > 200, "{seconds}");
        video.key = key;
        assert_eq!(version(&http, &video).await.unwrap(), Version::Song);
    }

    #[test]
    fn picks_the_audio() {
        let f = |kind: &str, rate: u64, url: &str| json!({"mimeType": kind, "bitrate": rate, "url": url, "contentLength": "99"});
        let mut dub = f("audio/mp4; codecs=\"mp4a.40.2\"", 900, "dub");
        dub["audioTrack"] = json!({"audioIsDefault": false});
        let r = json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "a"}, "streamingData": {"adaptiveFormats": [
            f("video/mp4; codecs=\"avc1\"", 5000, "video"), f("audio/webm; codecs=\"opus\"", 800, "opus"),
            f("audio/mp4; codecs=\"mp4a.40.5\"", 48, "low"), dub, f("audio/mp4; codecs=\"mp4a.40.2\"", 128, "good")]}});
        assert_eq!(audio_in(&r, "a", 200_000).unwrap(), ("good".into(), 99));
        assert_eq!(audio_in(&r, "a", 100).unwrap().0, "low");
        assert_eq!(audio_in(&r, "a", 10).unwrap().0, "low");
        assert!(audio_in(&r, "b", 200_000).is_err());
        let no = json!({"playabilityStatus": {"status": "ERROR", "reason": "Gone"}});
        assert_eq!(audio_in(&no, "a", 200_000).unwrap_err().to_string(), "Gone");
    }

    // Asks YouTube for the songs of a few searches, without yt-dlp: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_links_come_quickly() {
        let http = reqwest::Client::new();
        let (mut took, mut missed) = (vec![], vec![]);
        for words in ["Joji", "Kadim Al Sahir", "كاظم الساهر", "Fairuz", "Ed Sheeran", "Daft Punk"] {
            for s in search_songs(&http, words).await.unwrap().into_iter().take(5) {
                let from = std::time::Instant::now();
                match ask_for_audio(&http, &s.key).await {
                    Ok(l) => {
                        took.push(from.elapsed().as_millis());
                        assert!(l.fresh() && l.size > 100_000);
                        // The end of the file, where a half-allowed link is refused.
                        let r = http
                            .get(&l.url)
                            .header("User-Agent", &l.agent)
                            .header("Range", format!("bytes={}-{}", l.size - 1000, l.size - 1))
                            .send()
                            .await
                            .unwrap();
                        assert_eq!((r.status().as_u16(), r.bytes().await.unwrap().len()), (206, 1000), "{}", s.title);
                    }
                    Err(e) => missed.push(format!("{} ({}): {e:#}", s.title, s.key)),
                }
            }
        }
        took.sort_unstable();
        println!(
            "{} links, middle {} ms, slowest {} ms, missed {missed:?}",
            took.len(),
            took[took.len() / 2],
            took[took.len() - 1]
        );
        assert!(took.len() >= 25);
    }

    #[test]
    fn reads_durations_and_links() {
        assert_eq!(seconds("3:07"), 187);
        assert_eq!(seconds("1:02:03"), 3723);
        assert_eq!(seconds("5M plays"), 0);
        let l = link_of(&json!({"url": "https://x/y?a=1&expire=99999999999&b=2", "filesize": 10})).unwrap();
        assert!(l.fresh() && l.size == 10);
    }

    #[test]
    fn reads_an_account() {
        let menu = json!({"actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {"header": {"activeAccountHeaderRenderer": {
            "accountName": {"runs": [{"text": "Mira"}]}, "accountPhoto": {"thumbnails": [{"url": "https://a/s"}, {"url": "https://a/l"}]}}}}}}}]});
        assert_eq!(profile_in(&menu), Some(("Mira".into(), "https://a/l".into())));
        assert_eq!(profile_in(&json!({"actions": []})), None);
        assert!(
            needs_account("[youtube] x: Sign in to confirm your age") && needs_account("Private video. Sign in if")
        );
        assert!(!needs_account("Video unavailable") && !needs_account("yt-dlp isn't installed"));
    }

    #[test]
    fn reads_what_can_be_changed() {
        let v = json!({"c": [{"playlistAddToOptionRenderer": {"playlistId": "PL1", "title": {"runs": [{"text": "Road"}]}}},
            {"playlistAddToOptionRenderer": {"playlistId": "LM", "title": {"simpleText": "Liked"}}}, {"playlistAddToOptionRenderer": {"playlistId": "PL2", "title": {"simpleText": "Gym"}}}]});
        assert_eq!(editable_in(&v), [("PL1".to_owned(), "Road".to_owned()), ("PL2".into(), "Gym".into())]);
        let album = json!({"buttons": [{"toggleButtonRenderer": {"isToggled": true, "defaultServiceEndpoint": {"likeEndpoint": {"status": "LIKE", "target": {"playlistId": "OLAK"}}}}}]});
        assert_eq!(saving_in(&album), Some(Saving { id: "OLAK".into(), artist: false, on: true }));
        let artist =
            json!({"subscriptionButton": {"subscribeButtonRenderer": {"channelId": "UC1", "subscribed": false}}});
        assert_eq!(saving_in(&artist), Some(Saving { id: "UC1".into(), artist: true, on: false }));
        assert_eq!(saving_in(&Value::Null), None);
        let row = json!({"musicResponsiveListItemRenderer": {"playlistItemData": {"videoId": "v", "playlistSetVideoId": "s"}}});
        assert_eq!(places_in(&row), HashMap::from([("v".to_owned(), "s".to_owned())]));
    }

    // Made-up cookies, so YouTube turns them away: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_a_wrong_session_is_refused() {
        let s = Session {
            cookies:
                "SID=wrong; HSID=wrong; SSID=wrong; APISID=wrong; SAPISID=wrong/wrong; __Secure-3PAPISID=wrong/wrong"
                    .into(),
            ..Default::default()
        };
        let http = reqwest::Client::new();
        let (r, home) =
            tokio::join!(profile(&http, &s), post_as(&http, "browse", json!({"browseId": "FEmusic_home"}), Some(&s)));
        println!("{r:?}, home: {:?}", home.as_ref().map(signed_out));
        assert_eq!(r.unwrap(), None);
        assert!(home.is_err() || signed_out(&home.unwrap()));
    }

    #[test]
    fn finds_what_says_not_interested() {
        let menu = json!({"menuRenderer": {"items": [
            {"menuNavigationItemRenderer": {}},
            {"menuServiceItemRenderer": {"icon": {"iconType": "NOT_INTERESTED"}, "serviceEndpoint": {"feedbackEndpoint": {"feedbackToken": "T"}}}}]}});
        let tile = |menu: Value| {
            json!({"musicTwoRowItemRenderer": {"title": {"runs": [{"text": "Kite"}]}, "menu": menu,
            "navigationEndpoint": {"watchEndpoint": {"videoId": "v"}}}})
        };
        let page = |t: Value| {
            json!({"musicCarouselShelfRenderer": {"contents": [t],
            "header": {"musicCarouselShelfBasicHeaderRenderer": {"title": {"runs": [{"text": "For you"}]}}}}})
        };
        assert_eq!(shelves_in(&page(tile(menu)))[0].hides["v"], "T");
        assert!(shelves_in(&page(tile(json!({}))))[0].hides.is_empty());
    }

    #[test]
    fn home_opens_with_songs_then_new_releases() {
        let songs = |t: &str| Shelf { title: t.into(), songs: vec![NewSong::default()], ..Shelf::default() };
        let cards = |t: &str| Shelf { title: t.into(), cards: vec![Card::default()], ..Shelf::default() };
        let titles = |s: Vec<Shelf>| s.into_iter().map(|s| s.title).collect::<Vec<_>>();
        let feed = || vec![cards("Albums"), songs("Quick picks"), cards("Mixes")];
        assert_eq!(
            titles(arranged(feed(), Some(cards("New releases")))),
            ["Quick picks", "New releases", "Albums", "Mixes"]
        );
        // The account's own shelf is moved, not doubled.
        let own = [feed(), vec![cards("New Releases")]].concat();
        assert_eq!(
            titles(arranged(own, Some(cards("New releases")))),
            ["Quick picks", "New Releases", "Albums", "Mixes"]
        );
        assert_eq!(titles(arranged(vec![cards("A")], Some(cards("New releases")))), ["New releases", "A"]);
        assert_eq!(titles(arranged(feed(), None)), ["Quick picks", "Albums", "Mixes"]);
    }

    #[test]
    fn odd_answers_are_skipped() {
        assert!(songs_in(&json!({"musicResponsiveListItemRenderer": {"flexColumns": 3}})).is_empty());
        assert!(shelves_in(&json!([null, {"musicCarouselShelfRenderer": {}}])).is_empty());
    }

    // These ask YouTube itself: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_search_page_and_home() {
        let http = reqwest::Client::new();
        let (songs, cards, home) = tokio::join!(
            search_songs(&http, "Joji Glimpse of Us"),
            search_cards(&http, "Joji Smithereens", Kind::Albums),
            home(&http)
        );
        let songs = songs.unwrap();
        println!("{:#?}", songs[0]);
        assert!(songs[0].title.contains("Glimpse") && songs[0].artist.contains("Joji") && songs[0].duration > 100);
        assert!(songs[0].art.starts_with("https://") && !songs[0].album.is_empty());
        let cards = cards.unwrap();
        let album = page(&http, &cards[0].id, &cards[0].params).await.unwrap();
        println!("{} / {} / {} songs / {:?}", album.title, album.subtitle, album.songs.len(), album.songs[0]);
        assert!(album.songs.len() > 3 && !album.songs[0].artist.contains("plays") && !album.songs[0].art.is_empty());
        let home = home.unwrap();
        for s in &home {
            println!("{}: {} songs, {} cards", s.title, s.songs.len(), s.cards.len());
        }
        assert!(!home.is_empty());
        if let Some(c) = home.iter().flat_map(|s| &s.cards).find(|c| c.id.starts_with("VL")) {
            let p = page(&http, &c.id, &c.params).await.unwrap();
            println!("{}: {} songs", p.title, p.songs.len());
            assert!(p.songs.len() > 5);
        }
    }

    #[tokio::test]
    #[ignore]
    async fn live_discover_radio_and_artist() {
        let http = reqwest::Client::new();
        let (moods, discover, radio, artists) = tokio::join!(
            moods(&http),
            discover(&http),
            radio(&http, "FvOpPeKSf_4"),
            search_cards(&http, "Joji", Kind::Artists)
        );
        let moods = moods.unwrap();
        assert!(moods.len() == 2 && moods[1].1.len() > 10);
        for s in discover.unwrap() {
            println!("{}: {} songs, {} cards", s.title, s.songs.len(), s.cards.len());
        }
        let radio = radio.unwrap();
        assert!(radio.len() > 20 && radio.iter().all(|s| s.duration > 0 && !s.artist.is_empty()), "{radio:?}");
        let (mood, artist) = tokio::join!(page(&http, MOOD_PAGE, &moods[0].1[0].params), async {
            let a = &artists.unwrap()[0];
            page(&http, &a.id, &a.params).await
        });
        let (mood, artist) = (mood.unwrap(), artist.unwrap());
        println!("{}: {} cards", mood.title, mood.cards.len());
        assert!(!mood.title.is_empty() && mood.cards.len() > 5);
        println!(
            "{} ({}): {:?}",
            artist.title,
            artist.subtitle,
            artist.shelves.iter().map(|s| (&s.title, s.songs.len(), s.cards.len())).collect::<Vec<_>>()
        );
        assert!(artist.shelves.len() > 2 && !artist.songs.is_empty() && !artist.art.is_empty());
    }
}
