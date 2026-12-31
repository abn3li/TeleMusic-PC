//! Edit Info and Song Info.
use super::rows::{clock, model};
use super::sound::kind_of;
use super::{Core, with};
use crate::{App, Fact, art, db::Source};
use std::path::PathBuf;

impl Core {
    pub fn edit_open(&mut self, id: i64) {
        let Some(s) = self.db.song(id) else { return };
        self.edited = id;
        let app = self.app();
        app.set_edit_title(s.title.into());
        app.set_edit_artist(s.artist.into());
        app.set_edit_album(s.album.into());
        app.set_edit_art(s.art.into());
        app.set_edit_choices(model(vec![]));
        app.set_edit_note("".into());
        app.set_dialog("edit".into());
    }

    pub fn edit_find(&mut self, words: String) {
        if self.offline {
            self.app().set_edit_note("Offline Mode is on.".into());
            return;
        }
        self.app().set_edit_note("Looking for covers...".into());
        let (http, id) = (self.http.clone(), self.edited);
        self.spawn(async move { art::choices(&http, words.trim()).await }, move |c, r| {
            if c.edited != id {
                return;
            }
            let found = r.unwrap_or_default();
            c.app().set_edit_note(if found.is_empty() { "No covers found.".into() } else { "".into() });
            c.app().set_edit_choices(model(found.into_iter().map(Into::into).collect()));
        });
    }

    pub fn edit_picture(&mut self) {
        let (folder, id) = (self.data.join("covers"), self.edited);
        let work = async move {
            let file =
                rfd::AsyncFileDialog::new().add_filter("Pictures", &["jpg", "jpeg", "png", "webp"]).pick_file().await?;
            // A copy, so moving the picture later doesn't lose the cover.
            let name = format!("{id}-{:08x}", rand::random::<u32>());
            tokio::fs::create_dir_all(&folder).await.ok()?;
            tokio::fs::copy(file.path(), folder.join(&name)).await.ok()?;
            Some(folder.join(name))
        };
        self.spawn(work, move |c, path: Option<PathBuf>| {
            if let (Some(p), true) = (path, c.edited == id) {
                c.app().set_edit_art(format!("file:{}", p.display()).into());
            }
        });
    }

    pub fn edit_save(&mut self) {
        let app = self.app();
        let text = |t: slint::SharedString| t.trim().to_owned();
        let (title, artist, album, art) = (
            text(app.get_edit_title()),
            text(app.get_edit_artist()),
            text(app.get_edit_album()),
            text(app.get_edit_art()),
        );
        app.set_dialog("".into());
        if title.is_empty() {
            return;
        }
        let id = self.edited;
        _ = self.db.edit(id, &title, &artist, &album, &art);
        self.changed(id);
        if let Some(cur) = self.current.clone().filter(|s| s.id == id) {
            self.load_cover(&cur);
        }
        self.toast("Saved");
    }

    pub fn info_open(&mut self, id: i64) {
        self.app().set_facts(model(self.facts_of(id)));
        self.app().set_dialog("info".into());
    }

    pub fn facts_of(&self, id: i64) -> Vec<Fact> {
        let Some(s) = self.db.song(id) else { return vec![] };
        let (plays, bytes) = self.db.facts(id);
        let bytes = s.path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(bytes, |m| m.len() as i64);
        let mut out = vec![("Title", s.title.clone()), ("Artist", s.artist.clone()), ("Album", s.album.clone())];
        out.push(("Length", if s.duration > 0 { clock(s.duration as u64 * 1000) } else { String::new() }));
        out.push((
            "From",
            match s.source {
                Source::Telegram => "Telegram",
                Source::YouTube => "YouTube Music",
                Source::File => "This PC",
            }
            .into(),
        ));
        out.push(("Format", kind_of(&s)));
        if bytes > 0 {
            out.push(("Size", format!("{:.1} MB", bytes as f64 / 1e6)));
            if s.duration > 0 {
                out.push(("Bitrate", format!("about {} kbps", bytes * 8 / 1000 / s.duration)));
            }
        }
        out.push(("Played", if plays == 1 { "once".into() } else { format!("{plays} times") }));
        if let Some(l) = self.db.loudness(id) {
            out.push(("Loudness", format!("{:.1} LUFS", l.lufs)));
        }
        out.push(("Kept at", s.path.filter(|_| s.downloaded || s.source == Source::File).unwrap_or_default()));
        out.into_iter()
            .filter(|f| !f.1.is_empty())
            .map(|(name, value)| Fact { name: name.into(), value: value.into() })
            .collect()
    }
}

pub fn connect(app: &App) {
    on!(app.on_edit_open, |c, id| c.edit_open(id as i64));
    on!(app.on_edit_find, |c, words| c.edit_find(words.into()));
    on!(app.on_edit_picture, |c| c.edit_picture());
    on!(app.on_edit_save, |c| c.edit_save());
    on!(app.on_info_open, |c, id| c.info_open(id as i64));
}
