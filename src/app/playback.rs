//! Starting, stopping and moving between songs, and coming back to the last one after a restart.
use super::downloads::extension;
use super::rows::clock;
use super::upgrade::{self, Original};
use super::{Core, on_ui, versions, with};
use crate::{
    App, SongRow, addons,
    db::{Song, Source},
    player::Input,
    stream,
    youtube::{self, AudioLink},
};
use anyhow::{Context, Result};
use std::{future::Future, path::Path, time::Duration};

const SKIP_FADE: Duration = Duration::from_millis(400);

impl Core {
    /// Makes these songs the queue and plays from `start`.
    pub fn play_list(&mut self, ids: Vec<i64>, start: usize) {
        let ids = self.own_first(ids, start);
        self.queue.set(ids, start);
        self.failures = 0;
        self.start_current();
    }

    /// Plays the queue's own current song.
    pub fn start_current(&mut self) {
        match self.queue.current().and_then(|id| self.db.song(id)) {
            Some(song) => {
                self.link_retry = false;
                self.stand_in = None;
                self.start(song, Duration::ZERO);
            }
            None => self.stop(),
        }
    }

    /// Finds the song's sound and plays it. A later `start` makes this one's answer count for nothing.
    pub fn start(&mut self, song: Song, from: Duration) {
        let song = self.as_played(song);
        self.ticket += 1;
        let ticket = self.ticket;
        let changed = self.current.as_ref().is_none_or(|s| s.id != song.id);
        self.keep_loudness();
        if let Some(over) = self.handing_over.take() {
            self.player.hand_over(over);
        } else {
            self.player.stop();
        }
        self.player.set_paused(false);
        self.playing = true;
        self.idle = false;
        self.resume_at = from;
        self.current = Some(song.clone());
        self.copy = None;
        self.upgrade = None;
        self.compared = false;
        if from.is_zero() {
            _ = self.db.played(song.id);
            self.keep_queue();
        }
        let level = self.level(song.id);
        self.show_current(changed);

        let standing = self.standing_in(song.id);
        let better = !standing && self.wants_better(&song);
        // A copy whose addon is gone gives way to the original.
        let kept = song
            .path
            .as_ref()
            .filter(|p| !standing && Path::new(p).is_file() && (better || self.offline || !addons::is_copy(p)));
        if let Some(path) = kept {
            let ext = Path::new(path).extension().unwrap_or_default().to_string_lossy().into_owned();
            self.check_kept(&song);
            if addons::is_copy(path) {
                self.copy = Some(("Addon".into(), ext.to_uppercase()));
                self.compared = upgrade::is_compared(path);
            } else if better {
                self.begin_upgrade(&song);
                if let Some(u) = &mut self.upgrade {
                    u.original = Some((Original::File(path.into()), ext.clone()));
                }
            }
            let result = std::fs::File::open(path)
                .context("Couldn't open the file")
                .and_then(|f| self.player.play(Input::File(f), &ext, from, level));
            if let Err(e) = result {
                self.failed(format!("{e:#}"));
            }
            return;
        }
        if song.source == Source::File {
            self.failed("This file isn't on the PC any more".into());
            return;
        }
        if self.offline {
            self.failed("Offline Mode is on".into());
            return;
        }
        if standing {
            return self.start_twin(song, from, level);
        }
        // Before it's known whether this is a video, a copy of the wrong length would be looked for.
        if better && self.version(&song).is_some() {
            self.begin_upgrade(&song);
        }
        let dest = self.data.join("cache").join(format!("{}.{}", song.id, extension(&song)));
        let origin = self.origin(&song);
        let id = song.id;
        let work = async move {
            let (origin, link) = origin.await?;
            let stream = stream::open(origin, dest, move |path| on_ui(move |c| c.cached(id, &path))).await?;
            anyhow::Ok((stream, link))
        };
        self.spawn(work, move |c, r| {
            if let Ok((_, Some((video, link)))) = &r {
                c.links.insert(video.clone(), link.clone());
            }
            if c.ticket != ticket {
                return;
            }
            if better && c.upgrade.is_none() {
                let song = c.as_played(song.clone());
                c.begin_upgrade(&song);
                c.current = Some(song);
            }
            if let (Ok((stream, _)), Some(u)) = (&r, &mut c.upgrade) {
                u.original = Some((Original::Stream(stream.again()), extension(&song).into()));
            }
            let result = r.and_then(|(stream, _)| c.player.play(Input::Stream(stream), extension(&song), from, level));
            if let Err(e) = result {
                c.failed(format!("{e:#}"));
            }
        });
    }

    /// Whether this Telegram song plays its YouTube copy now.
    pub fn standing_in(&self, id: i64) -> bool {
        self.stand_in.as_ref().is_some_and(|s| s.0 == id)
    }

    /// Plays the song's YouTube copy. The copy isn't kept as the song's own file: next time
    /// Telegram is asked again.
    fn start_twin(&mut self, song: Song, from: Duration, level: f32) {
        let (ticket, id, http) = (self.ticket, song.id, self.http.clone());
        let known = self.on_youtube(id);
        let dest = self.data.join("cache").join(format!("{id}.youtube.m4a"));
        let work = async move {
            let key = super::likes::twin(&http, &song, known).await?;
            let link = youtube::audio_link(&http, &key).await?;
            let file = stream::YouTubeFile::new(http, key.clone(), link);
            // Once it's whole its name goes; what plays still reads it to the end.
            anyhow::Ok((key, stream::open(stream::Origin::YouTube(file), dest, |p| _ = std::fs::remove_file(p)).await?))
        };
        self.spawn(work, move |c, r| {
            if let Ok((key, _)) = &r {
                c.found_on_youtube(id, key);
            }
            if c.ticket != ticket {
                return;
            }
            match r.and_then(|(_, stream)| c.player.play(Input::Stream(stream), "m4a", from, level)) {
                Ok(()) => c.toast("Telegram couldn't play this song, so this is its YouTube copy"),
                Err(e) => c.failed(format!("{e:#}")),
            }
        });
    }

    /// Where to fetch the song from, with a YouTube link worth remembering if one was looked up.
    #[allow(clippy::type_complexity)]
    pub fn origin(
        &self,
        song: &Song,
    ) -> impl Future<Output = Result<(stream::Origin, Option<(String, AudioLink)>)>> + Send + use<> {
        let (tg, http, song, plays) = (self.tg.clone(), self.http.clone(), song.clone(), self.plays(song));
        let version = self.version(&song);
        let known = self.links.get(&plays).filter(|l| l.fresh() && version.is_some()).cloned();
        async move {
            if song.source == Source::Telegram {
                let tg = tg.context("Sign in to Telegram in Settings to play this song")?;
                let document = tokio::time::timeout(Duration::from_secs(25), tg.document(&song.key))
                    .await
                    .context("Telegram isn't answering")??;
                return Ok((stream::Origin::Telegram(tg, Box::new(document)), None));
            }
            let (key, link) = match known {
                Some(l) => (plays, l),
                None => {
                    let (key, link, learned) = versions::link(&http, &song, version).await?;
                    if let Some(v) = learned {
                        on_ui(move |c| c.keep_version(&song.key, &v));
                    }
                    (key, link)
                }
            };
            let file = stream::YouTubeFile::new(http, key.clone(), link.clone());
            Ok((stream::Origin::YouTube(file), Some((key, link))))
        }
    }

    /// A song that couldn't play: asks for a new link once, then goes on to the next.
    pub fn failed(&mut self, why: String) {
        let Some(song) = self.current.clone() else { return };
        self.player.stop();
        #[cfg(debug_assertions)]
        eprintln!("failed: {} ({}): {why}", song.title, song.key);
        let paused = !self.playing;
        // An addon's copy let it down: the original goes on from the same place.
        if self.copy.take().is_some() {
            self.addons.refuse(song.id);
            let mut song = self.db.song(song.id).unwrap_or(song);
            if song.path.as_deref().is_some_and(addons::is_copy) {
                _ = std::fs::remove_file(song.path.take().unwrap());
                _ = self.db.set_file(song.id, None, false);
            }
            let at = self.resume_at;
            self.start(song, at);
            if paused {
                self.set_playing(false);
            }
            return;
        }
        // A remembered YouTube link can stop working early: look it up once more.
        if self.links.remove(&self.plays(&song)).is_some() && !self.link_retry {
            self.link_retry = true;
            let at = self.resume_at;
            self.start(song, at);
            if paused {
                self.set_playing(false);
            }
            return;
        }
        // The same song on YouTube goes on from the same place.
        if song.source == Source::Telegram && self.twins && !self.offline && !self.standing_in(song.id) {
            self.stand_in = Some((song.id, why));
            let at = self.resume_at;
            self.start(song, at);
            if paused {
                self.set_playing(false);
            }
            return;
        }
        // What was wrong in the first place says more than why its copy failed too.
        let why = self.stand_in.take().filter(|s| s.0 == song.id).map_or(why, |s| s.1);
        self.failures += 1;
        self.handing_over = None;
        self.toast(format!("Couldn't play {}: {why}", song.title));
        if !paused && self.failures < 3 && self.queue.next(true).is_some_and(|id| id != song.id) {
            self.start_current();
        } else {
            self.idle = true;
            self.set_playing(false);
        }
    }

    /// Nothing left to play.
    pub fn stop(&mut self) {
        self.ticket += 1;
        self.player.stop();
        (self.upgrade, self.ahead) = (None, None);
        self.current = None;
        self.playing = false;
        self.app().set_player_open(false);
        self.app().set_current(SongRow::default());
        self.set_playing(false);
    }

    pub fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.player.set_paused(!playing);
        self.app().set_playing(playing);
        #[cfg(windows)]
        if let Some(k) = &mut self.keys {
            k.playback(playing, self.resume_at);
        }
    }

    pub fn toggle_play(&mut self) {
        if self.current.is_none() {
            return;
        }
        if self.idle {
            self.failures = 0;
            // After a restart the song goes on from where it was.
            let at = std::mem::take(&mut self.resume_at);
            match self.current.clone().filter(|_| !at.is_zero()) {
                Some(song) => {
                    self.link_retry = false;
                    self.stand_in = None;
                    self.start(song, at)
                }
                None => self.start_current(),
            }
        } else {
            self.set_playing(!self.playing);
        }
    }

    /// The song just skipped to comes in over the end of this one, if it can sound at once.
    fn fade_skip(&mut self) {
        let next = self.queue.current().and_then(|id| self.db.song(id));
        let wanted = self.fade_skips && self.crossfade > 0 && !self.player.exact;
        if wanted && self.playing && !self.idle && next.is_some_and(|s| self.is_ready(&s)) {
            self.handing_over = Some(SKIP_FADE);
        }
    }

    pub fn next(&mut self) {
        self.failures = 0;
        if self.queue.next(false).is_some() {
            self.fade_skip();
            self.start_current();
        }
    }

    pub fn previous(&mut self) {
        // Early in a song Previous goes back one; later it starts the song again.
        if self.player.poll().position > Duration::from_secs(4) {
            self.seek_to(Duration::ZERO);
        } else if self.queue.previous().is_some() {
            self.fade_skip();
            self.start_current();
        }
    }

    pub fn length(&self) -> Duration {
        let tagged = self.current.as_ref().map_or(0, |s| s.duration.max(0) as u64);
        Duration::from_secs(tagged)
    }

    pub fn seek_to(&mut self, to: Duration) {
        if self.current.is_some() && !self.idle {
            self.resume_at = to;
            self.player.seek(to);
            self.tick();
        } else if self.current.is_some() {
            // Not started yet: it will start from there.
            self.resume_at = to;
            self.show_place();
        }
    }

    /// How far the song is, and how long.
    fn place(&mut self) -> (Duration, Duration) {
        if self.idle {
            return (self.resume_at, self.length());
        }
        let now = self.player.poll();
        (now.position, now.duration.unwrap_or_else(|| self.length()))
    }

    /// The place of a song that hasn't started yet.
    fn show_place(&self) {
        let app = self.app();
        let (ms, length) = (self.resume_at.as_millis() as u64, self.length().as_millis().max(1000) as u64);
        app.set_position((ms as f32 / length as f32).min(1.0));
        app.set_time_now(clock(ms).into());
        app.set_time_left(format!("-{}", clock(length.saturating_sub(ms))).into());
    }

    /// Turning the record by hand moves through the song: a full turn is a quarter of it, but 20
    /// seconds at least and 90 at most, as in the phone app.
    fn turn_record(&mut self, turns: f32, done: bool) {
        let (at, length) = self.place();
        let length = length.as_secs_f32();
        if self.current.is_none() || length <= 0.0 {
            return;
        }
        let to = (at.as_secs_f32() + turns * (length / 4.0).clamp(20.0, 90.0)).clamp(0.0, length * 0.999);
        if done {
            self.app().set_turned_to("".into());
            self.seek_to(Duration::from_secs_f32(to));
        } else {
            self.app().set_turned_to(clock((to * 1000.0) as u64).into());
        }
    }

    /// Whether an addon should be asked for a better copy of the song.
    pub fn wants_better(&self, s: &Song) -> bool {
        let on = match s.source {
            Source::YouTube => self.better[0],
            Source::Telegram => self.better[1],
            Source::File => false,
        };
        on && !self.offline && self.addons.gives_copies() && addons::improvable(s)
    }

    /// Writes down the queue, for the next start.
    pub fn keep_queue(&self) {
        let (ids, at) = self.queue.saved();
        _ = self.db.set_setting("queue", &serde_json::json!({"ids": ids, "at": at}).to_string());
    }

    /// Writes down how far the song is, for the next start.
    pub fn keep_place(&self) {
        let ms = if self.current.is_some() { self.resume_at.as_millis() } else { 0 };
        _ = self.db.set_setting("place", &ms.to_string());
        self.keep_queue();
    }

    /// Puts back the song and queue from last time, paused.
    pub fn go_on(&mut self) {
        let saved: serde_json::Value =
            self.db.setting("queue").and_then(|q| serde_json::from_str(&q).ok()).unwrap_or_default();
        let all: Vec<i64> = saved["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        let Some(id) = all.get(saved["at"].as_u64().unwrap_or(0) as usize).copied() else { return };
        // Songs only seen in passing were forgotten since.
        let ids: Vec<i64> = all.into_iter().filter(|i| self.db.song(*i).is_some()).collect();
        let (Some(at), Some(song)) = (ids.iter().position(|i| *i == id), self.db.song(id)) else { return };
        self.queue.set(ids, at);
        self.resume_at = Duration::from_millis(self.db.setting("place").and_then(|p| p.parse().ok()).unwrap_or(0));
        self.current = Some(song.clone());
        self.idle = true;
        self.show_current(true);
        let app = self.app();
        app.set_buffering(false);
        app.set_playing(false);
        self.show_place();
        #[cfg(windows)]
        if let Some(k) = &mut self.keys {
            k.playback(false, self.resume_at);
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_play_row, |c, i| {
        let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
        c.play_list(ids, i as usize)
    });
    on!(app.on_play_all, |c, shuffle| {
        let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
        if c.queue.shuffle != shuffle {
            c.queue.toggle_shuffle();
        }
        let start = if shuffle { rand::random_range(0..ids.len().max(1)) } else { 0 };
        c.play_list(ids, start)
    });
    on!(app.on_play_next, |c, id| {
        let id = c.own_first(vec![id as i64], 0)[0];
        if c.queue.play_next(id) {
            c.start_current()
        } else {
            c.show_queue();
            c.toast("Playing next")
        }
    });
    on!(app.on_toggle_play, |c| c.toggle_play());
    on!(app.on_next, |c| c.next());
    on!(app.on_previous, |c| c.previous());
    on!(app.on_seek, |c, v| {
        let length = c.place().1;
        c.seek_to(length.mul_f32(v.clamp(0.0, 0.999)))
    });
    on!(app.on_seek_by, |c, s| {
        let (at, length) = c.place();
        let to = (at.as_secs_f32() + s as f32).max(0.0);
        // Past the end only a song that sounds can go: it ends then.
        let to = if c.idle { to.min(length.as_secs_f32() * 0.999) } else { to };
        c.seek_to(Duration::from_secs_f32(to))
    });
    on!(app.on_turn_record, |c, turns, done| c.turn_record(turns, done));
    on!(app.on_set_volume, |c, v| {
        c.app().set_volume(v);
        c.muted = None;
        // Loudness is heard on a curve; a straight line bunches everything at the quiet end.
        c.player.set_volume(v * v);
        _ = c.db.set_setting("volume", &v.to_string())
    });
    on!(app.on_toggle_mute, |c| {
        let now = c.app().get_volume();
        let to = match c.muted.take() {
            Some(v) if now == 0.0 => v,
            _ => 0.0,
        };
        c.app().set_volume(to);
        c.player.set_volume(to * to);
        if to == 0.0 {
            c.muted = Some(if now > 0.0 { now } else { 1.0 })
        }
    });
    on!(app.on_toggle_shuffle, |c| {
        c.queue.toggle_shuffle();
        c.show_queue()
    });
    on!(app.on_toggle_repeat, |c| {
        c.queue.toggle_repeat();
        c.show_queue()
    });
    on!(app.on_jump, |c, i| {
        if c.queue.jump(i as usize).is_some() {
            c.failures = 0;
            c.fade_skip();
            c.start_current()
        }
    });
    on!(app.on_queue_remove, |c, i| {
        c.queue.remove(i as usize);
        c.show_queue()
    });
    on!(app.on_queue_move, |c, from, to| {
        c.queue.move_to(from as usize, to as usize);
        c.show_queue()
    });
    on!(app.on_queue_up, |c, i| {
        c.queue.move_up(i as usize);
        c.show_queue()
    });
}
