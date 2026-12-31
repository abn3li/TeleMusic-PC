//! Playlists brought in from Spotify and YouTube.
use super::pages::TURNED_AWAY;
use super::{Core, on_ui, with};
use crate::{
    App,
    db::{NewSong, Source},
    import, youtube,
};
use anyhow::{Context, Result};
use std::{future::Future, time::Duration};

impl Core {
    pub fn import_link(&mut self, text: String) {
        let link = match import::parse(&text) {
            Ok(l) => l,
            Err(e) => return self.app().set_import_text(e.to_string().into()),
        };
        if self.offline {
            return self.app().set_import_text("Offline Mode is on.".into());
        }
        let http = self.http.clone();
        match link {
            import::Link::YouTube(id) => self.import_found(async move {
                let p = youtube::page(&http, &format!("VL{id}"), "")
                    .await
                    .context("This playlist couldn't be opened. Is it public?")?;
                let n = p.songs.len();
                Ok((p.title, p.songs, n, None))
            }),
            import::Link::Spotify(path) => self.import_tracks(async move { import::spotify(&http, &path).await }),
        }
    }

    /// Finds each of a list's songs on YouTube Music, and saves them as a playlist.
    pub fn import_tracks(&mut self, list: impl Future<Output = Result<(String, Vec<import::Track>)>> + Send + 'static) {
        let http = self.http.clone();
        self.import_found(async move {
            let (name, tracks) = list.await?;
            let mut stopped = None;
            let (total, mut found, mut refused) = (tracks.len(), vec![], 0);
            // One search at a time with a rest between: YouTube turns away a connection
            // that asks too fast, and then the app's own search stops working too.
            for (i, t) in tracks.iter().enumerate() {
                match import::find(&http, t).await {
                    Ok(song) => {
                        found.extend(song);
                        refused = 0;
                    }
                    Err(e) if youtube::turned_away(&e) || refused == 2 => {
                        stopped = Some(i);
                        break;
                    }
                    Err(_) => refused += 1,
                }
                on_ui(move |c| c.app().set_import_text(format!("Finding songs: {} of {total}", i + 1).into()));
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            Ok((name, found, total, stopped))
        });
    }

    pub fn import_found(
        &mut self,
        work: impl Future<Output = Result<(String, Vec<NewSong>, usize, Option<usize>)>> + Send + 'static,
    ) {
        if self.app().get_import_busy() {
            return;
        }
        self.app().set_import_busy(true);
        self.app().set_import_text("Reading the playlist...".into());
        self.spawn(work, |c, r: Result<(String, Vec<NewSong>, usize, Option<usize>)>| {
            c.app().set_import_busy(false);
            match r {
                Ok((_, songs, _, stopped)) if songs.is_empty() => {
                    c.app().set_import_text(if stopped.is_some() { TURNED_AWAY } else { "No songs were found in it." }.into())
                }
                Ok((name, songs, total, stopped)) => {
                    let text = match stopped {
                        Some(at) => format!("{} Stopped at song {at} of {total}. {TURNED_AWAY} Importing the same link again adds the rest.", c.import_songs(&name, &songs, at)),
                        None => c.import_songs(&name, &songs, total),
                    };
                    c.app().set_import_text(text.into());
                    c.refresh();
                }
                Err(e) => c.app().set_import_text(format!("{e:#}").into()),
            }
        });
    }

    pub fn import_songs(&mut self, name: &str, songs: &[NewSong], total: usize) -> String {
        let name = if name.is_empty() { "Imported" } else { name };
        // Importing the same playlist again fills the one already here.
        let have = self.db.playlists().unwrap_or_default().into_iter().find(|p| p.1 == name).map(|p| p.0);
        let Some(list) = have.or_else(|| self.db.create_playlist(name).ok()) else {
            return "Couldn't save the playlist.".into();
        };
        let ids = self.db.upsert_all(Source::YouTube, songs, true).unwrap_or_default();
        for id in &ids {
            _ = self.db.add_to_playlist(list, *id);
        }
        let missing = total - songs.len();
        match missing {
            0 => format!("{name}: {total} songs are in your library."),
            n => format!(
                "{name}: {} of {total} songs are in your library. {n} weren't found on YouTube Music.",
                total - n
            ),
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_import_link, |c, text| c.import_link(text.into()));
}
