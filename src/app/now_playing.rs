//! The full player: the song's cover, lyrics and queue.
use super::radio::company;
use super::rows::{model, row};
use super::{Core, with};
use crate::{
    App, LyricLine, LyricWord, art,
    db::{Song, Source},
    lyrics, words,
};
use slint::Image;
use std::time::Duration;

pub fn app_lyrics(app: &App, lines: &[lyrics::Line], others: &[String]) {
    let rows = lines.iter().enumerate().map(|(i, l)| {
        let other = others.get(i).cloned().unwrap_or_default();
        let rtl = lyrics::is_rtl(&l.text);
        // Two scripts in one line change direction midway: that's left to the text itself.
        let words = if !app.get_by_word()
            || l.words.iter().any(|w| w.text.chars().any(char::is_alphabetic) && lyrics::is_rtl(&w.text) != rtl)
        {
            &[]
        } else {
            l.words.as_slice()
        };
        let words = model(
            words
                .iter()
                .map(|w| LyricWord { text: w.text.as_str().into(), from: w.from as i32, to: w.to as i32 })
                .collect(),
        );
        LyricLine {
            text: l.text.as_str().into(),
            rtl,
            other_rtl: lyrics::is_rtl(&other),
            other: other.into(),
            words,
            picked: false,
        }
    });
    app.set_lyric(-1);
    app.set_lyrics(model(rows.collect()));
}

impl Core {
    /// The player's side page, for the song playing now.
    pub fn side_open(&mut self) {
        let Some(song) = self.current.clone() else { return };
        let app = self.app();
        match app.get_side_panel().as_str() {
            "info" => app.set_now_facts(model(self.facts_of(song.id))),
            "similar" => {
                app.set_similar(model(vec![]));
                app.set_similar_note(
                    if self.offline { "Offline Mode is on." } else { "Looking for similar songs..." }.into(),
                );
                self.similar.clear();
                if self.offline {
                    return;
                }
                let id = song.id;
                self.spawn(company(self.http.clone(), song), move |c, r| {
                    if c.current.as_ref().is_none_or(|s| s.id != id) {
                        return;
                    }
                    let songs: Vec<Song> =
                        c.keep_streams(&r.unwrap_or_default()).into_iter().filter(|s| s.id != id).collect();
                    c.similar = songs.iter().map(|s| s.id).collect();
                    c.app().set_similar_note("No similar songs found.".into());
                    c.app().set_similar(model(songs.iter().map(row).collect()));
                });
            }
            _ => {}
        }
    }

    /// Tells the window about the playing song.
    pub fn show_current(&mut self, changed: bool) {
        let Some(song) = self.current.clone() else { return };
        let app = self.app();
        app.set_current(row(&song));
        app.set_playing(true);
        app.set_buffering(true);
        self.show_queue();
        #[cfg(windows)]
        if let Some(k) = &mut self.keys {
            k.song(&song);
            k.playback(true, Duration::ZERO);
        }
        if !changed {
            return;
        }
        let app = self.app();
        app.set_position(0.0);
        app.set_time_now("0:00".into());
        app.set_cover(Image::default());
        app.set_backdrop(Image::default());
        app.set_signal(model(vec![]));
        app.set_quality("".into());
        app.set_translate_note("".into());
        self.load_cover(&song);
        self.side_open();
        self.lines.clear();
        app_lyrics(&self.app(), &[], &[]);
        self.shift = self.db.setting(&format!("shift:{}", song.id)).and_then(|v| v.parse().ok()).unwrap_or(0);
        self.show_shift();
        self.load_lyrics(&song, false);
    }

    pub fn load_cover(&self, song: &Song) {
        if song.art.is_empty() {
            return;
        }
        let (http, dir, url, id) = (self.http.clone(), self.data.join("art"), song.art.clone(), song.id);
        let work = async move {
            let cover = art::load(&http, &dir, &url, 720).await?;
            let behind = tokio::task::spawn_blocking({
                let cover = cover.clone();
                move || art::backdrop(&cover)
            })
            .await?;
            anyhow::Ok((cover, behind))
        };
        self.spawn(work, move |c, r| {
            if let (Ok((cover, behind)), true) = (r, c.current.as_ref().is_some_and(|s| s.id == id)) {
                let (r, g, b) = art::tint(&cover);
                c.app().set_tint(slint::Color::from_rgb_u8(r, g, b));
                c.app().set_cover(Image::from_rgba8(cover));
                c.cover_changed();
                if let Some(b) = behind {
                    c.app().set_backdrop(Image::from_rgba8(b));
                }
            }
        });
    }

    /// `again` asks every source, whatever is kept.
    pub fn load_lyrics(&mut self, song: &Song, again: bool) {
        self.share_mode(false);
        self.app().set_lyrics_looking(false);
        if let Some((plain, synced)) = self.db.lyrics(song.id).filter(|_| !again) {
            self.lines = lyrics::parse(&plain, &synced);
            self.show_lines();
            return;
        }
        if self.offline {
            self.app().set_lyrics_note("Offline Mode is on.".into());
            return;
        }
        self.app().set_lyrics_note("Looking for lyrics...".into());
        self.app().set_lyrics_looking(true);
        let (http, id, title, artist) = (self.http.clone(), song.id, song.title.clone(), song.artist.clone());
        let wanted = words::Wanted {
            title: title.clone(),
            artist: artist.clone(),
            seconds: song.duration,
            video: (song.source == Source::YouTube).then(|| song.key.clone()),
        };
        let addons = self.addons.gives_lyrics().then(|| self.addons.asker());
        let work = async move {
            let found = words::find(&http, &wanted).await;
            match addons {
                Some(a) if !matches!(found, Ok(Some(_))) => a.lyrics(&title, &artist).await.map(Some).map_or(found, Ok),
                _ => found,
            }
        };
        self.spawn(work, move |c, r| {
            if let Ok(Some((plain, synced))) = &r {
                _ = c.db.set_lyrics(id, plain, synced);
            }
            if c.current.as_ref().is_none_or(|s| s.id != id) {
                return;
            }
            c.app().set_lyrics_looking(false);
            if again && !matches!(r, Ok(Some(_))) && !c.lines.is_empty() {
                return c.toast("Nothing better found");
            }
            match r {
                Ok(Some((plain, synced))) => {
                    c.lines = lyrics::parse(&plain, &synced);
                    c.show_lines();
                }
                Ok(None) => c.app().set_lyrics_note("No lyrics found for this song.".into()),
                Err(_) => c.app().set_lyrics_note("Couldn't look for lyrics.".into()),
            }
        });
    }

    pub fn language_name(&self) -> &'static str {
        lyrics::LANGUAGES.iter().find(|l| l.0 == self.language).map_or("Arabic", |l| l.1)
    }

    /// The lyrics, with their translation if it's wanted and known; else asks for it.
    pub fn show_lines(&mut self) {
        let Some(id) = self.current.as_ref().map(|s| s.id) else { return };
        self.app().set_translate_note("".into());
        let known = if self.translating {
            self.db.translation(id, &self.language).filter(|t| t.len() == self.lines.len())
        } else {
            None
        };
        app_lyrics(&self.app(), &self.lines, known.as_deref().unwrap_or(&[]));
        if !self.translating || known.is_some() || self.lines.is_empty() || self.offline {
            return;
        }
        self.app().set_translate_note("Translating...".into());
        let (http, lang) = (self.http.clone(), self.language.clone());
        let lines: Vec<String> = self.lines.iter().map(|l| l.text.clone()).collect();
        let to = lang.clone();
        self.spawn(async move { lyrics::translate(&http, &lines, &to).await }, move |c, r| {
            if let Ok(t) = &r {
                _ = c.db.set_translation(id, &lang, t);
            }
            if c.current.as_ref().is_none_or(|s| s.id != id) || c.language != lang {
                return;
            }
            c.app().set_translate_note("".into());
            match r {
                Ok(t) if c.translating => app_lyrics(&c.app(), &c.lines, &t),
                Ok(_) => {}
                Err(_) => c.toast("Couldn't translate these lyrics"),
            }
        });
    }

    pub fn show_shift(&self) {
        let s = self.shift as f32 / 1000.0;
        self.app().set_lyrics_shift(if self.shift == 0 { "".into() } else { format!("{s:+.2} s").into() });
    }

    pub fn show_queue(&self) {
        let ids = self.queue.next_in_queue().iter().chain(self.queue.up_next()).take(200);
        let rows = ids.filter_map(|id| self.db.song(*id)).map(|s| row(&s)).collect();
        let app = self.app();
        app.set_queue(model(rows));
        app.set_shuffle(self.queue.shuffle);
        app.set_repeat(self.queue.repeat as i32);
    }
}

pub fn connect(app: &App) {
    on!(app.on_side_open, |c| c.side_open());
    on!(app.on_play_similar, |c, i| c.play_list(c.similar.clone(), i as usize));
    on!(app.on_set_vinyl, |c, v| {
        c.app().set_vinyl(v);
        _ = c.db.set_setting("vinyl", if v { "1" } else { "0" })
    });
    on!(app.on_lyrics_again, |c| {
        if let Some(s) = c.current.clone().filter(|_| !c.app().get_lyrics_looking()) {
            c.load_lyrics(&s, true)
        }
    });
    on!(app.on_set_by_word, |c, v| {
        c.app().set_by_word(v);
        _ = c.db.set_setting("by_word", if v { "1" } else { "0" });
        c.show_lines()
    });
    on!(app.on_lyric_clicked, |c, i| {
        if c.app().get_sharing() {
            return c.share_pick(i as usize);
        }
        if let Some(at) = c.lines.get(i as usize).and_then(|l| l.at) {
            c.seek_to(Duration::from_millis(at.max(0) as u64))
        }
    });
    on!(app.on_set_translating, |c, v| {
        c.translating = v;
        c.keep("translating", v);
        c.app().set_translating(v);
        c.show_lines()
    });
    on!(app.on_set_language, |c, name| {
        if let Some(l) = lyrics::LANGUAGES.iter().find(|l| l.1 == name.as_str()) {
            c.language = l.0.into();
            _ = c.db.set_setting("language", l.0);
            c.app().set_language(name);
            c.show_lines()
        }
    });
    on!(app.on_shift_lyrics, |c, by| {
        c.shift = if by == 0 { 0 } else { c.shift + by as i64 };
        if let Some(s) = &c.current {
            _ = c.db.set_setting(&format!("shift:{}", s.id), &c.shift.to_string());
        }
        c.show_shift()
    });
}
