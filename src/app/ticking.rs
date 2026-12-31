//! What happens while a song plays: progress, getting the next one ready, the sleep timer.
use super::covers::ART;
use super::downloads::here;
use super::rows::clock;
use super::{Core, Sleep, with};
use crate::{
    App, addons,
    db::{Song, Source},
    lyrics, youtube,
};
use slint::Model;
use std::time::{Duration, Instant};

impl Core {
    /// Ten times a second.
    pub fn tick(&mut self) {
        self.check_account();
        let fresh = ART.with_borrow_mut(|a| {
            std::mem::take(&mut a.dirty).then(|| {
                a.version += 1;
                a.version
            })
        });
        if let Some(v) = fresh {
            self.app().set_art_version(v);
        }
        self.sleep_tick();
        self.send_likes();
        self.look_at_output();
        let sounding = self.playing && !self.idle && self.current.is_some() && !self.player.poll().loading;
        self.listen(sounding);
        self.clip_tick();
        if self.current.is_none() || self.idle {
            return;
        }
        if self.player.device_lost() {
            let (song, at) = (self.current.clone().unwrap(), self.resume_at);
            let playing = self.playing;
            self.start(song, at);
            self.set_playing(playing);
            return;
        }
        let now = self.player.poll();
        if let Some(e) = now.error {
            // A kept copy that won't play is thrown away and fetched again next time.
            if let Some(s) =
                self.current.clone().filter(|s| s.path.is_some() && !s.downloaded && s.source != Source::File)
                && !now.no_device
            {
                self.player.stop();
                _ = s.path.map(std::fs::remove_file);
                _ = self.db.set_file(s.id, None, false);
            }
            // Without a sound device another copy won't sound either.
            if now.no_device {
                self.stand_in = self.current.as_ref().map(|s| (s.id, e.clone()));
            }
            self.failed(e);
            return;
        }
        if now.finished {
            self.failures = 0;
            if matches!(self.sleep, Some(Sleep::SongEnd)) {
                self.set_sleep(0);
                self.queue.next(true);
                self.resume_at = Duration::ZERO;
                self.idle = true;
                self.set_playing(false);
                self.toast("Good night");
            } else if self.queue.next(true).is_some() {
                self.start_current();
            } else {
                self.resume_at = Duration::ZERO;
                self.idle = true;
                self.set_playing(false);
            }
            return;
        }
        self.upgrade_tick(&now);
        // Another take of the song, or only a piece of it.
        let song_length = self.current.as_ref().map_or(0, |s| s.duration);
        if self.copy.is_some()
            && !self.compared
            && song_length > 0
            && now.duration.is_some_and(|d| (d.as_secs_f32() - song_length as f32).abs() > addons::SLACK as f32 + 1.0)
        {
            self.failed("The addon's copy is another length".into());
            return;
        }
        let length = now.duration.filter(|d| !d.is_zero()).unwrap_or_else(|| self.length());
        if !now.loading {
            self.resume_at = now.position;
            self.failures = 0;
        }
        // Not only on closing: the power can go, too.
        if self.playing && self.kept_at.elapsed() > Duration::from_secs(20) {
            self.kept_at = Instant::now();
            self.keep_place();
        }
        // The next song starts early enough to be heard as this one goes.
        let over = Duration::from_secs(if self.player.exact { 0 } else { self.crossfade });
        if !over.is_zero()
            && self.playing
            && !now.loading
            && length > over * 3
            && now.position + over + Duration::from_millis(400) >= length
            && self.queue.goes_on()
            && !matches!(self.sleep, Some(Sleep::SongEnd))
            && !self.album_goes_on()
            && self.next_is_ready()
        {
            self.handing_over = Some(over);
            self.queue.next(true);
            self.start_current();
            return;
        }
        let ms = now.position.as_millis() as u64;
        let app = self.app();
        app.set_buffering(now.loading);
        app.set_position(if length.is_zero() {
            0.0
        } else {
            (now.position.as_secs_f32() / length.as_secs_f32()).min(1.0)
        });
        app.set_time_now(clock(ms).into());
        app.set_time_left(format!("-{}", clock((length.as_millis() as u64).saturating_sub(ms))).into());
        // Slightly early, so a line lights up as it's sung.
        app.set_lyric(lyrics::active(&self.lines, ms as i64 + 150 + self.shift).map_or(-1, |i| i as i32));
        if ms > 3000 {
            self.prefetch_next();
            self.find_company();
        }
        if !now.loading && self.app().get_signal().row_count() == 0 {
            self.show_signal();
        }
    }

    /// Moves the light along the words being sung.
    pub fn light_words(&mut self) {
        let ms = (self.player.poll().position.as_millis() as i64 + self.shift) as i32;
        let app = self.app();
        let seen = app.get_player_open() && self.playing && !self.idle && app.get_side_panel() == "lyrics";
        if seen && self.lines.iter().any(|l| !l.words.is_empty()) {
            app.set_lyric_ms(ms);
        }
    }

    /// Looks up the next song's YouTube link early, so it starts at once.
    pub fn prefetch_next(&mut self) {
        let Some(song) = self.coming() else { return };
        let song = self.as_played(song);
        // First of all whether it's a video: its song has another link and length.
        if self.version(&song).is_none() && song.path.is_none() && !self.offline {
            let (asked, done) = (format!("version:{}", song.key), format!("versioned:{}", song.key));
            if self.prefetching.insert(asked) {
                let http = self.http.clone();
                return self.spawn(async move { (youtube::version(&http, &song).await, song.key) }, |c, (v, key)| {
                    if let Ok(v) = v {
                        c.keep_version(&key, &v);
                    }
                    c.prefetching.insert(done);
                });
            }
            if !self.prefetching.contains(&done) {
                return;
            }
        }
        if self.wants_better(&song) && self.prefetching.insert(format!("addon:{}", song.id)) {
            let (asker, song) = (self.addons.asker(), song.clone());
            self.rt.spawn(async move { asker.look(&song).await });
        }
        if self.wants_better(&song) {
            self.upgrade_ahead(&song);
        }
        let key = self.plays(&song);
        let known = self.links.get(&key).is_some_and(|l| l.fresh());
        if self.offline
            || song.source != Source::YouTube
            || song.path.is_some()
            || known
            || !self.prefetching.insert(key.clone())
        {
            return;
        }
        let http = self.http.clone();
        self.spawn(async move { (youtube::audio_link(&http, &key).await, key) }, |c, (r, key)| {
            // A failed lookup stays marked, so it isn't tried ten times a second.
            if let Ok(link) = r {
                c.prefetching.remove(&key);
                c.links.insert(key, link);
            }
        });
    }

    /// The song after this one, if the list has one.
    pub fn coming(&self) -> Option<Song> {
        self.db.song(*self.queue.next_in_queue().first().or(self.queue.up_next().first())?)
    }

    /// The next song is from the same album, whose songs were made to follow each other.
    fn album_goes_on(&self) -> bool {
        let (Some(now), Some(next)) = (&self.current, self.coming()) else { return false };
        self.keep_albums && !now.album.is_empty() && now.album == next.album
    }

    pub fn next_is_ready(&self) -> bool {
        // At the end with Repeat on, the list starts over: that song has been played and kept.
        self.coming().is_none_or(|s| self.is_ready(&s))
    }

    /// Whether the song can sound at once: here already, or its link known.
    pub fn is_ready(&self, song: &Song) -> bool {
        here(song) || song.source == Source::Telegram || self.links.get(&self.plays(song)).is_some_and(|l| l.fresh())
    }

    pub fn set_sleep(&mut self, minutes: i32) {
        self.sleep = match minutes {
            0 => None,
            -1 => Some(Sleep::SongEnd),
            m => Some(Sleep::At(Instant::now() + Duration::from_secs(m as u64 * 60))),
        };
        self.app().set_sleep_text(if minutes == -1 { "Song end".into() } else { "".into() });
        self.sleep_tick();
    }

    pub fn sleep_tick(&mut self) {
        let Some(Sleep::At(end)) = self.sleep else { return };
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.set_sleep(0);
            if self.playing && !self.idle {
                self.set_playing(false);
                self.toast("Good night");
            }
            return;
        }
        let text: slint::SharedString = format!("{} min", left.as_secs().div_ceil(60)).into();
        if self.app().get_sleep_text() != text {
            self.app().set_sleep_text(text);
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_set_sleep, |c, m| c.set_sleep(m));
}
