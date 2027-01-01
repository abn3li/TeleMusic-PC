//! Likes that also go to the YouTube account. One made with no internet waits here until it can go.
//! A Telegram song is looked for on YouTube Music first, and the user is asked when it isn't certain.
use super::own::start_of;
use super::rows::{clock, row};
use super::{Core, View, with};
use crate::{
    App, account,
    addons::same_song,
    db::{Filter, NewSong, Song, Sort, Source},
    youtube,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

/// Until the next try when YouTube couldn't be reached.
const AGAIN: Duration = Duration::from_secs(60);
/// Between two likes of many.
const PACE: Duration = Duration::from_millis(500);
/// Two recordings of a song may differ this many seconds in length.
const NEAR: i64 = 5;

#[derive(Default)]
pub struct State {
    /// Telegram songs too.
    pub telegram: bool,
    /// A like taken back here is taken back there.
    pub take_back: bool,
    /// Goes up with every like made or taken back here.
    pub changes: u64,
    /// (song, liked), the oldest first.
    waiting: VecDeque<(i64, bool)>,
    sending: bool,
    rest: Option<Instant>,
    /// The user knows YouTube couldn't be reached.
    unreached: bool,
    /// Songs found on YouTube that may be the liked one.
    asks: VecDeque<(i64, NewSong)>,
    asking: bool,
}

#[derive(Debug, PartialEq)]
enum Match {
    Sure(usize),
    Maybe(usize),
    None,
}

enum Outcome {
    /// With the song's id on YouTube.
    Sent(String),
    Ask(Box<NewSong>),
    NotThere,
    Refused,
    Unreached,
}

/// Which of the songs found is this one. The title, artist and length must all agree to be sure.
fn pick(song: &Song, found: &[NewSong]) -> Match {
    let apart = |f: &NewSong| (f.duration - song.duration).abs();
    let near = |f: &NewSong| song.duration > 0 && f.duration > 0 && apart(f) <= NEAR;
    let best = |fits: &dyn Fn(&NewSong) -> bool| {
        (0..found.len()).filter(|i| fits(&found[*i])).min_by_key(|i| apart(&found[*i]))
    };
    if let Some(i) = best(&|f| near(f) && same_song(&song.title, &song.artist, &f.title, &f.artist)) {
        return Match::Sure(i);
    }
    // The same title by a name written another way, or the same song at another length.
    let maybe = best(&|f| {
        same_song(&song.title, &song.artist, &f.title, &f.artist)
            || near(f) && same_song(&song.title, "one", &f.title, "one")
    });
    maybe.map_or(Match::None, Match::Maybe)
}

/// One row for a song liked here and on YouTube, and the ids of those that are in both places.
fn merged(mut songs: Vec<Song>, known: &HashMap<i64, String>) -> (Vec<Song>, HashSet<i64>) {
    let there = || songs.iter().filter(|s| s.source == Source::YouTube);
    let keys: HashSet<&str> = there().map(|s| s.key.as_str()).collect();
    let mut starts: HashMap<String, Vec<&Song>> = HashMap::new();
    for s in there() {
        starts.entry(start_of(&s.title)).or_default().push(s);
    }
    let (mut twins, mut hidden) = (HashSet::new(), HashSet::new());
    for s in songs.iter().filter(|s| s.source != Source::YouTube) {
        let twin = match known.get(&s.id) {
            Some(k) => keys.get(k.as_str()).copied(),
            None => starts.get(&start_of(&s.title)).and_then(|found| {
                let same = found.iter().find(|f| same_song(&s.title, &s.artist, &f.title, &f.artist));
                same.map(|f| f.key.as_str())
            }),
        };
        if let Some(k) = twin {
            twins.insert(s.id);
            hidden.insert(k.to_owned());
        }
    }
    songs.retain(|s| s.source != Source::YouTube || !hidden.contains(&s.key));
    (songs, twins)
}

fn match_key(song: i64) -> String {
    format!("on_youtube:{song}")
}

/// The song's id on YouTube, when a search there finds surely the same recording.
pub async fn twin(http: &reqwest::Client, song: &Song, known: Option<String>) -> anyhow::Result<String> {
    if let Some(k) = known {
        anyhow::ensure!(k != "-", "It isn't on YouTube");
        return Ok(k);
    }
    let mut found = youtube::look_up(http, &format!("{} {}", song.title, song.artist)).await?;
    found.truncate(8);
    match pick(song, &found) {
        Match::Sure(i) => Ok(found.swap_remove(i).key),
        _ => anyhow::bail!("It wasn't found on YouTube"),
    }
}

async fn send(http: reqwest::Client, song: Song, known: Option<String>, liked: bool) -> Outcome {
    let key = match known {
        Some(k) => k,
        None => match youtube::look_up(&http, &format!("{} {}", song.title, song.artist)).await {
            Err(_) => return Outcome::Unreached,
            Ok(mut found) => {
                found.truncate(8);
                match pick(&song, &found) {
                    Match::Sure(i) => found.swap_remove(i).key,
                    Match::Maybe(i) => return Outcome::Ask(Box::new(found.swap_remove(i))),
                    Match::None => return Outcome::NotThere,
                }
            }
        },
    };
    match youtube::rate(&http, &key, liked).await {
        Ok(()) => Outcome::Sent(key),
        Err(e) if youtube::unreached(&e) => Outcome::Unreached,
        Err(_) => Outcome::Refused,
    }
}

impl Core {
    pub fn open_likes(&mut self) {
        self.likes.telegram = self.on("youtube_likes_telegram", true);
        self.app().set_yt_likes_telegram(self.likes.telegram);
        self.likes.take_back = self.on("youtube_unlikes", true);
        self.app().set_yt_unlikes(self.likes.take_back);
        let kept = self.db.setting("youtube_waiting").and_then(|v| serde_json::from_str(&v).ok());
        self.likes.waiting = kept.unwrap_or_default();
    }

    /// Liked Songs: those liked here and in the account, each once, and the ids of those in both.
    pub fn liked(&self, sort: Sort) -> (Vec<Song>, HashSet<i64>) {
        merged(self.db.songs(Filter::Liked, sort).unwrap_or_default(), &self.db.on_youtube())
    }

    /// Keeps the account's likes as they were just read, and shows them.
    pub fn keep_account_likes(&mut self, songs: &[NewSong]) {
        // Ones taken back here may not have reached YouTube yet.
        let back: HashSet<i64> = self.likes.waiting.iter().filter(|w| !w.1).map(|w| w.0).collect();
        let back_there: HashSet<String> = back.iter().filter_map(|id| self.on_youtube(*id)).collect();
        let kept = self.keep_streams(songs);
        let ids: Vec<i64> =
            kept.iter().filter(|s| !back.contains(&s.id) && !back_there.contains(&s.key)).map(|s| s.id).collect();
        if self.db.account_likes() == ids.iter().copied().collect() {
            return;
        }
        _ = self.db.set_account_likes(&ids);
        if matches!(self.view, View::Library | View::Liked) { self.refresh() } else { self.show_counts() }
    }

    fn keep_waiting(&self) {
        _ = self.db.set_setting("youtube_waiting", &serde_json::to_string(&self.likes.waiting).unwrap_or_default());
    }

    /// Likes meant for an account that has gone, or no longer wanted there.
    pub fn forget_likes(&mut self) {
        self.likes.waiting.clear();
        self.likes.asks.clear();
        self.keep_waiting();
    }

    /// Someone signed in: likes still waiting go only to the account they were made for.
    pub fn likes_belong_to(&mut self, name: &str) {
        if self.db.setting("youtube_waiting_for").is_some_and(|n| n != name) {
            self.forget_likes();
            _ = self.db.set_account_likes(&[]);
        }
        _ = self.db.set_setting("youtube_waiting_for", name);
    }

    /// Likes a song or takes the like back, here and on YouTube.
    pub fn set_like(&mut self, id: i64, liked: bool) {
        let Some(song) = self.db.song(id).filter(|s| s.liked != liked) else { return };
        let goes = match song.source {
            Source::YouTube => liked || self.likes.take_back,
            // Taking back means something only for a like that was sent.
            Source::Telegram => {
                self.likes.telegram && (liked || self.likes.take_back && self.on_youtube(id).is_some_and(|k| k != "-"))
            }
            Source::File => false,
        };
        let goes = goes && self.account.likes && account::signed_in();
        if !liked && !goes && self.db.account_likes().contains(&id) {
            return self.toast("It's liked on YouTube. Turn on Take likes back too in Settings to remove it");
        }
        self.likes.changes += 1;
        _ = self.db.set_liked(id, liked);
        if !liked && goes {
            let there = if song.source == Source::YouTube { Some(song.key.clone()) } else { self.on_youtube(id) };
            _ = self.db.drop_account_like(&there.unwrap_or_default());
        }
        self.changed(id);
        if !self.account.likes || !account::signed_in() {
            return;
        }
        self.likes.waiting.retain(|w| w.0 != id);
        self.likes.asks.retain(|a| a.0 != id);
        if goes {
            self.likes.waiting.push_back((id, liked));
        }
        self.keep_waiting();
        self.likes.rest = None;
        if goes && self.offline {
            self.toast("YouTube gets this like when Offline Mode is off");
        }
        self.send_likes();
    }

    /// The song's id on YouTube as found before; "-" when the user said it isn't there.
    pub fn on_youtube(&self, id: i64) -> Option<String> {
        self.db.setting(&match_key(id))
    }

    pub fn found_on_youtube(&self, id: i64, key: &str) {
        _ = self.db.set_setting(&match_key(id), key);
    }

    /// Sends the likes that wait, one after another. Called often.
    pub fn send_likes(&mut self) {
        self.ask_next();
        let l = &self.likes;
        if l.sending || self.offline || l.rest.is_some_and(|t| t > Instant::now()) || !account::signed_in() {
            return;
        }
        let Some(&(id, liked)) = l.waiting.front() else { return };
        let known = self.on_youtube(id);
        let song = self.db.song(id).filter(|_| known.as_deref() != Some("-"));
        let Some(song) = song else { return self.like_done(id, liked) };
        let known = if song.source == Source::YouTube { Some(song.key.clone()) } else { known };
        self.likes.sending = true;
        let (http, turn) = (self.http.clone(), self.account.turn);
        self.spawn(send(http, song.clone(), known, liked), move |c, r| {
            c.likes.sending = false;
            if c.account.turn != turn {
                return;
            }
            if !matches!(r, Outcome::Unreached) {
                c.likes.unreached = false;
            }
            match r {
                Outcome::Unreached => {
                    if !std::mem::replace(&mut c.likes.unreached, true) {
                        c.toast("Couldn't reach YouTube. The like goes there later.");
                    }
                    c.likes.rest = Some(Instant::now() + AGAIN);
                    return;
                }
                Outcome::Sent(key) if song.source != Source::YouTube => {
                    _ = c.db.set_setting(&match_key(id), &key);
                    c.toast(if liked { "Liked on YouTube too" } else { "Like taken back on YouTube too" });
                }
                Outcome::Sent(_) => {}
                Outcome::Ask(found) => {
                    // The answer may have changed while it was looked for.
                    if c.likes.waiting.contains(&(id, true)) {
                        c.likes.asks.push_back((id, *found));
                    }
                }
                Outcome::NotThere => c.toast(format!("{} isn't on YouTube Music. The like is kept here.", song.title)),
                Outcome::Refused => c.toast("YouTube didn't take the like. It's kept here."),
            }
            c.like_done(id, liked);
            // A long list goes at a pace YouTube doesn't mind.
            c.likes.rest = (c.likes.waiting.len() > 3).then(|| Instant::now() + PACE);
            c.send_likes();
        });
    }

    /// The liked YouTube songs, from before their likes went to the account.
    fn old_likes(&self) -> Vec<i64> {
        let liked = self.db.songs(Filter::Liked, Sort::Added).unwrap_or_default();
        let sent = self.db.account_likes();
        let waiting = |id| sent.contains(&id) || self.likes.waiting.iter().any(|w| w.0 == id);
        // The oldest first, so the account lists them in the same order.
        liked.iter().rev().filter(|s| s.source == Source::YouTube && !waiting(s.id)).map(|s| s.id).collect()
    }

    fn ask_old_likes(&mut self) {
        match self.old_likes().len() {
            0 => self.toast("None of your liked songs are from YouTube"),
            n => {
                self.app().set_old_likes(n as i32);
                self.app().set_dialog("old-likes".into());
            }
        }
    }

    fn send_old_likes(&mut self) {
        self.app().set_dialog("".into());
        let songs = self.old_likes();
        self.toast(format!(
            "Liking {} on YouTube",
            if songs.len() == 1 { "1 song".into() } else { format!("{} songs", songs.len()) }
        ));
        self.likes.waiting.extend(songs.into_iter().map(|id| (id, true)));
        self.keep_waiting();
        self.likes.rest = None;
        self.send_likes();
    }

    /// Unless it changed meanwhile, this like needs nothing more.
    fn like_done(&mut self, id: i64, liked: bool) {
        self.likes.waiting.retain(|w| *w != (id, liked));
        self.keep_waiting();
    }

    /// Shows the next "Is this the same song?", when nothing else is open.
    fn ask_next(&mut self) {
        let app = self.app();
        if self.likes.asking {
            // Closed without an answer: not the same song, for now.
            if app.get_dialog() != "same" {
                self.likes.asking = false;
                self.likes.asks.pop_front();
            }
            return;
        }
        let Some((id, found)) = self.likes.asks.front() else { return };
        if app.get_dialog() != "" {
            return;
        }
        let Some(song) = self.db.song(*id) else {
            self.likes.asks.pop_front();
            return;
        };
        app.set_same_mine(row(&song));
        app.set_same_found(crate::SongRow {
            title: found.title.as_str().into(),
            artist: found.artist.as_str().into(),
            art: found.art.as_str().into(),
            time: clock(found.duration.max(0) as u64 * 1000).into(),
            ..Default::default()
        });
        app.set_dialog("same".into());
        self.likes.asking = true;
    }

    fn same_answer(&mut self, yes: bool) {
        self.app().set_dialog("".into());
        self.likes.asking = false;
        let Some((id, found)) = self.likes.asks.pop_front() else { return };
        _ = self.db.set_setting(&match_key(id), if yes { &found.key } else { "-" });
        if yes {
            self.likes.waiting.push_back((id, true));
            self.keep_waiting();
            self.send_likes();
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_like, |c, id| {
        if let Some(s) = c.db.song(id as i64) {
            c.set_like(s.id, !s.liked)
        }
    });
    on!(app.on_same_answer, |c, yes| c.same_answer(yes));
    on!(app.on_ask_old_likes, |c| c.ask_old_likes());
    on!(app.on_send_old_likes, |c| c.send_old_likes());
    on!(app.on_set_yt_unlikes, |c, v| {
        c.keep("youtube_unlikes", v);
        c.likes.take_back = v;
        c.app().set_yt_unlikes(v)
    });
    on!(app.on_set_yt_likes_telegram, |c, v| {
        c.keep("youtube_likes_telegram", v);
        c.likes.telegram = v;
        c.app().set_yt_likes_telegram(v)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(title: &str, artist: &str, duration: i64) -> NewSong {
        NewSong { title: title.into(), artist: artist.into(), duration, ..Default::default() }
    }

    #[test]
    fn a_song_liked_in_both_places_shows_once() {
        let song = |id, source, key: &str, title: &str| Song {
            id,
            source,
            key: key.into(),
            title: title.into(),
            artist: "Someone".into(),
            album: String::new(),
            duration: 200,
            art: String::new(),
            path: None,
            downloaded: false,
            liked: true,
            mime: String::new(),
        };
        let songs = vec![
            song(1, Source::Telegram, "1:1", "Kite"),
            song(2, Source::YouTube, "a", "Kite (Official Audio)"),
            song(3, Source::YouTube, "b", "Boat"),
            song(4, Source::Telegram, "1:2", "boat"),
            song(5, Source::Telegram, "1:3", "Sea"),
            song(6, Source::YouTube, "c", "Sea"),
            song(7, Source::Telegram, "1:4", "Rain"),
            song(8, Source::YouTube, "d", "Rain (Official Video)"),
            song(9, Source::YouTube, "e", "Rain (Live)"),
        ];
        // The user said Sea isn't the same song.
        let known = HashMap::from([(1, "a".to_owned()), (5, "-".to_owned())]);
        let (shown, twins) = merged(songs, &known);
        assert_eq!(shown.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 4, 5, 6, 7, 9]);
        assert_eq!(twins, HashSet::from([1, 4, 7]));
    }

    #[test]
    fn only_a_full_match_is_sure() {
        let song = Song {
            id: 1,
            source: Source::Telegram,
            key: "1:2".into(),
            title: "Kite".into(),
            artist: "Someone".into(),
            album: String::new(),
            duration: 200,
            art: String::new(),
            path: None,
            downloaded: false,
            liked: false,
            mime: String::new(),
        };
        let sure = [found("Kite (Live)", "Someone", 200), found("Kite", "Someone", 204), found("Kite", "Someone", 201)];
        assert_eq!(pick(&song, &sure), Match::Sure(2));
        assert_eq!(pick(&song, &[found("Kite", "Someone", 240)]), Match::Maybe(0));
        assert_eq!(pick(&song, &[found("Kite", "S. One", 202)]), Match::Maybe(0));
        assert_eq!(pick(&song, &[found("Kite", "Other", 300), found("Boat", "Someone", 200)]), Match::None);
    }
}
