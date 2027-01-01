//! Songs like this one, for Start Radio and Autoplay.
use super::{Core, with};
use crate::{
    App,
    db::{NewSong, Song, Source},
    import, youtube,
};
use anyhow::{Context, Result};

/// Songs like this one. A song from elsewhere is found on YouTube Music first.
pub async fn company(http: reqwest::Client, song: Song) -> Result<Vec<NewSong>> {
    youtube::radio(&http, &youtube_key(&http, song).await?).await
}

/// The song's id on YouTube.
pub async fn youtube_key(http: &reqwest::Client, song: Song) -> Result<String> {
    if song.source == Source::YouTube {
        return Ok(song.key);
    }
    let t = import::Track { title: song.title, artist: song.artist, seconds: song.duration };
    Ok(import::find(http, &t).await?.context("not on YouTube Music")?.key)
}

impl Core {
    /// Plays songs like this one.
    pub fn radio(&mut self, id: i64) {
        let Some(song) = self.db.song(id) else { return };
        if self.offline {
            self.toast("Offline Mode is on");
            return;
        }
        self.toast(format!("Starting a radio from {}", song.title));
        let work = company(self.http.clone(), song);
        self.spawn(work, move |c, r| match r {
            Ok(songs) if !songs.is_empty() => {
                let mut ids = vec![id];
                ids.extend(c.keep_streams(&songs).iter().map(|s| s.id).filter(|x| *x != id));
                if c.current.as_ref().is_some_and(|s| s.id == id) && !c.idle {
                    // It's playing already: only what follows changes.
                    let ids = c.own_first(ids, 0);
                    c.queue.set(ids, 0);
                    c.show_queue();
                } else {
                    c.play_list(ids, 0);
                }
            }
            _ => c.toast("Couldn't start a radio from this song"),
        });
    }

    /// Autoplay: similar songs after the last one, when that's from YouTube or plays in place of one.
    pub fn find_company(&mut self) {
        let Some(song) = self.current.clone() else { return };
        if !self.autoplay
            || self.offline
            || self.queue.goes_on()
            || self.queue.repeat != crate::queue::Repeat::Off
            || (song.source != Source::YouTube && !self.instead_of.contains_key(&song.id))
            || self.radio_for == song.id
        {
            return;
        }
        self.radio_for = song.id;
        let id = song.id;
        self.spawn(company(self.http.clone(), song), move |c, r| {
            if let (Ok(songs), true) = (r, c.current.as_ref().is_some_and(|s| s.id == id)) {
                let ids: Vec<i64> = c.keep_streams(&songs).iter().map(|s| s.id).collect();
                let ids = c.own_first(ids, 0);
                c.queue.extend(&ids);
                c.show_queue();
            }
        });
    }
}

pub fn connect(app: &App) {
    on!(app.on_radio, |c, id| c.radio(id as i64));
    on!(app.on_set_autoplay, |c, v| {
        c.autoplay = v;
        c.keep("autoplay", v);
        c.app().set_autoplay(v)
    });
}
