//! Songs kept on this PC: the cache, downloads and Offline Mode.
use super::covers::ART;
use super::{Core, View, on_ui, with};
use crate::{
    App,
    db::{Db, Song, Source},
    player, stream,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub fn extension(s: &Song) -> &'static str {
    if s.source == Source::YouTube {
        return "m4a";
    }
    match s.mime.as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/aac" => "aac",
        _ => "mp3", // only a hint: the file's own header decides
    }
}

/// Throws away what no song knows of: pieces that were arriving when the app last closed, and
/// copies that were in use when they should have gone.
pub fn sweep_cache(db: &Db, cache: &Path) {
    let Ok(known) = db.cached_files() else { return };
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let known: HashSet<String> = known.iter().map(|k| name(Path::new(&k.1))).collect();
    for f in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        if !known.contains(&name(&f.path())) && f.file_type().is_ok_and(|t| t.is_file()) {
            _ = std::fs::remove_file(f.path());
        }
    }
}

/// A name Windows accepts.
pub fn file_name(s: &Song) -> String {
    let name: String = format!("{} - {}", s.artist, s.title)
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .take(120)
        .collect();
    name.trim_matches([' ', '.']).to_owned()
}

/// Whether the song can play with no internet.
pub fn here(s: &Song) -> bool {
    s.path.as_ref().is_some_and(|p| Path::new(p).is_file())
}

/// The ending of the copy already here, or of the one that would come.
fn ending(s: &Song) -> String {
    let kept = s.path.as_deref().map(Path::new).filter(|p| p.is_file()).and_then(|p| p.extension()?.to_str());
    kept.unwrap_or(extension(s)).to_owned()
}

/// Brings the song's file to `dest`: from the copy already here, or from where the song lives.
async fn bring(
    song: Song,
    origin: impl Future<Output = anyhow::Result<(stream::Origin, Option<(String, crate::youtube::AudioLink)>)>>,
    dest: &Path,
) -> anyhow::Result<()> {
    match song.path.filter(|p| Path::new(p).is_file()) {
        Some(kept) => _ = tokio::fs::copy(kept, dest).await?,
        None => stream::save(origin.await?.0, dest).await?,
    }
    Ok(())
}

impl Core {
    /// A song has fully arrived: keeps its file and makes room by dropping the oldest.
    pub fn cached(&mut self, id: i64, path: &Path) {
        if let Some(s) = self.db.song(id).filter(|s| !s.downloaded) {
            // The original and an addon's copy aren't both kept.
            if let Some(old) = s.path.filter(|p| Path::new(p) != path) {
                _ = std::fs::remove_file(old);
            }
            _ = self.db.set_file(id, Some(&path.to_string_lossy()), false);
        }
        let playing = self.current.as_ref().map(|s| s.id);
        let files: Vec<_> = self.db.cached_files().unwrap_or_default();
        let sized: Vec<_> =
            files.into_iter().map(|(id, p)| (id, std::fs::metadata(&p).map_or(0, |m| m.len()), p)).collect();
        let mut total: u64 = sized.iter().map(|f| f.1).sum();
        for (old, size, p) in sized {
            if total <= self.cache_limit << 30 {
                break;
            }
            if Some(old) != playing && old != id && std::fs::remove_file(&p).is_ok() {
                _ = self.db.set_file(old, None, false);
                total -= size;
            }
        }
    }

    pub fn clear_cache(&mut self) {
        let playing = self.current.as_ref().map(|s| s.id);
        for (id, path) in self.db.cached_files().unwrap_or_default() {
            let gone = std::fs::remove_file(&path).is_ok() || !Path::new(&path).exists();
            if Some(id) != playing && gone {
                _ = self.db.set_file(id, None, false);
            }
        }
        self.show_settings("storage");
        self.toast("Cleared. Your downloads weren't touched.");
    }

    pub fn download(&mut self, id: i64) {
        let Some(song) = self.db.song(id).filter(|s| s.source != Source::File) else { return };
        if song.downloaded {
            if song.path.is_some_and(|p| Path::new(&p).exists() && std::fs::remove_file(&p).is_err()) {
                self.toast("The file is in use. Stop the song and try again.");
                return;
            }
            _ = self.db.set_file(id, None, false);
            self.changed(id);
            return;
        }
        if self.offline && song.path.is_none() {
            self.toast("Offline Mode is on");
            return;
        }
        if !self.downloading.insert(id) {
            return;
        }
        self.toast(format!("Downloading {}", song.title));
        let folder = self.downloads.clone();
        let origin = self.origin(&song);
        let work = async move {
            tokio::fs::create_dir_all(&folder).await?;
            let ext = ending(&song);
            let mut dest = folder.join(format!("{}.{ext}", file_name(&song)));
            // The name is taken at once: another song called the same may be arriving too.
            if std::fs::File::create_new(&dest).is_err() {
                dest = folder.join(format!("{} ({}).{ext}", file_name(&song), song.id));
            }
            if let Err(e) = bring(song, origin, &dest).await {
                if std::fs::metadata(&dest).is_ok_and(|m| m.len() == 0) {
                    _ = std::fs::remove_file(&dest);
                }
                return Err(e);
            }
            anyhow::Ok(dest)
        };
        self.spawn(work, move |c, r| {
            c.downloading.remove(&id);
            let title = c.db.song(id).map(|s| s.title).unwrap_or_default();
            match r {
                Ok(path) => {
                    // The copy the streaming cache kept isn't needed any more, unless it's playing.
                    if let Some(kept) = c.db.song(id).and_then(|s| s.path) {
                        _ = std::fs::remove_file(kept);
                    }
                    _ = c.db.set_file(id, Some(&path.to_string_lossy()), true);
                    if let Some(art) = player::read_tags(&path).ok().map(|t| t.art).filter(|a| !a.is_empty())
                        && c.db.song(id).is_some_and(|s| s.art.is_empty())
                    {
                        _ = c.db.set_info(id, &art, "");
                    }
                    c.toast(format!("Downloaded {title}"));
                    c.changed(id);
                }
                Err(e) => c.toast(format!("Couldn't download {title}: {e:#}")),
            }
        });
    }

    /// A copy of the song's file wherever the user likes, to send or keep.
    fn save_copy(&mut self, id: i64) {
        let Some(song) = self.db.song(id) else { return };
        if !here(&song) && (self.offline || song.source == Source::File) {
            return self.toast("This song isn't on this PC");
        }
        let origin = self.origin(&song);
        let (title, ending) = (song.title.clone(), ending(&song));
        let work = async move {
            let dialog = rfd::AsyncFileDialog::new().add_filter("Song", &[&ending]);
            let to = dialog.set_file_name(format!("{}.{ending}", file_name(&song))).save_file().await?;
            on_ui(|c| c.toast("Saving a copy..."));
            Some(bring(song, origin, to.path()).await)
        };
        self.spawn(work, move |c, r| match r {
            Some(Ok(())) => c.toast(format!("Saved a copy of {title}")),
            Some(Err(e)) => c.toast(format!("Couldn't save {title}: {e:#}")),
            None => {}
        });
    }

    /// The song's own file, for songs the user can find as one.
    fn file_of(&self, id: i64) -> Option<PathBuf> {
        let song = self.db.song(id).filter(|s| (s.downloaded || s.source == Source::File) && here(s))?;
        song.path.map(PathBuf::from)
    }

    /// The file itself goes to the clipboard, to be pasted in a chat or a folder.
    fn copy_file(&mut self, id: i64) {
        let Some(path) = self.file_of(id) else { return self.toast("The file isn't on this PC any more") };
        let done = arboard::Clipboard::new().and_then(|mut c| c.set().file_list(&[path]));
        self.toast(if done.is_ok() {
            "File copied. Paste it in a chat or a folder."
        } else {
            "Couldn't copy the file"
        });
    }

    fn show_file(&mut self, id: i64) {
        let Some(path) = self.file_of(id) else { return self.toast("The file isn't on this PC any more") };
        let mut explorer = std::process::Command::new("explorer");
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(&mut explorer, format!("/select,\"{}\"", path.display()));
        _ = explorer.spawn();
    }

    fn pick_downloads_folder(&mut self) {
        let from = self.downloads.clone();
        let work = async move {
            let dialog = rfd::AsyncFileDialog::new();
            let dialog = if from.is_dir() { dialog.set_directory(from) } else { dialog };
            Some(dialog.pick_folder().await?.path().to_owned())
        };
        self.spawn(work, |c, folder| {
            let Some(folder) = folder else { return };
            _ = c.db.set_setting("downloads_folder", &folder.to_string_lossy());
            c.app().set_downloads_folder(folder.display().to_string().into());
            c.downloads = folder;
            c.toast("New downloads go there. The ones you have stay where they are.");
        });
    }

    pub fn download_all(&mut self) {
        let ids: Vec<i64> =
            self.shown().iter().filter(|s| !s.downloaded && s.source != Source::File).map(|s| s.id).collect();
        self.toast(match ids.len() {
            0 => "All of these are on this PC".into(),
            1 => "Downloading 1 song".into(),
            n => format!("Downloading {n} songs"),
        });
        for id in ids {
            self.download(id);
        }
    }

    pub fn set_offline(&mut self, on: bool) {
        self.offline = on;
        self.keep("offline", on);
        ART.with_borrow_mut(|a| a.offline = on);
        self.app().set_offline(on);
        self.toast(if on { "Offline Mode is on. Only songs on this PC play." } else { "Offline Mode is off" });
        if on {
            self.tg = None;
        }
        self.connect_telegram();
        if !matches!(self.view, View::Settings(_)) {
            self.show();
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_download, |c, id| c.download(id as i64));
    on!(app.on_save_copy, |c, id| c.save_copy(id as i64));
    on!(app.on_copy_file, |c, id| c.copy_file(id as i64));
    on!(app.on_show_file, |c, id| c.show_file(id as i64));
    on!(app.on_pick_downloads_folder, |c| c.pick_downloads_folder());
    on!(app.on_download_all, |c| c.download_all());
    on!(app.on_clear_cache, |c| c.clear_cache());
    on!(app.on_set_cache_limit, |c, g| {
        c.cache_limit = g.max(1) as u64;
        _ = c.db.set_setting("cache_limit", &g.to_string());
        c.app().set_cache_limit(g)
    });
    on!(app.on_set_offline, |c, v| c.set_offline(v));
}
