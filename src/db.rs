//! The library on disk.
use crate::sound::Loudness;
use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Telegram,
    YouTube,
    File,
}

impl Source {
    fn tag(self) -> &'static str {
        match self {
            Source::Telegram => "tg",
            Source::YouTube => "yt",
            Source::File => "file",
        }
    }
    fn from_tag(tag: &str) -> Self {
        match tag {
            "tg" => Source::Telegram,
            "yt" => Source::YouTube,
            _ => Source::File,
        }
    }
}

/// `key` is the song's own id at its source: "chat:message", a video id, or a file path.
#[derive(Clone, Debug)]
pub struct Song {
    pub id: i64,
    pub source: Source,
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: i64,
    pub art: String,
    /// A complete copy on this PC: a download, or a file the streaming cache kept.
    pub path: Option<String>,
    pub downloaded: bool,
    pub liked: bool,
    pub mime: String,
}

#[derive(Clone, Debug, Default)]
pub struct NewSong {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: i64,
    pub art: String,
    pub size: i64,
    pub mime: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sort {
    Added,
    Title,
    Artist,
}

pub enum Filter<'a> {
    All,
    Liked,
    Telegram,
    Downloaded,
    /// Kept as they played, the last played first.
    Cached,
    Recent,
    Album(&'a str),
    Artist(&'a str),
    Playlist(i64),
}

/// An album or artist: its name, how many songs, a cover, when its last song was added, and whose it is.
pub type Group = (String, i64, String, i64, String);

pub struct Db(pub(crate) Connection);

const COLS: &str = "s.id,s.source,s.key,s.title,s.artist,s.album,s.duration,s.art,s.path,s.downloaded,(s.liked OR s.id IN (SELECT song FROM account_likes)),s.mime";

fn song(r: &Row) -> rusqlite::Result<Song> {
    Ok(Song {
        id: r.get(0)?,
        source: Source::from_tag(&r.get::<_, String>(1)?),
        key: r.get(2)?,
        title: r.get(3)?,
        artist: r.get(4)?,
        album: r.get(5)?,
        duration: r.get(6)?,
        art: r.get(7)?,
        path: r.get(8)?,
        downloaded: r.get(9)?,
        liked: r.get(10)?,
        mime: r.get(11)?,
    })
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    fn init(c: Connection) -> Result<Self> {
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS songs(
              id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, key TEXT NOT NULL,
              title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL DEFAULT '',
              duration INTEGER NOT NULL DEFAULT 0, art TEXT NOT NULL DEFAULT '', path TEXT,
              downloaded INTEGER NOT NULL DEFAULT 0, liked INTEGER NOT NULL DEFAULT 0,
              size INTEGER NOT NULL DEFAULT 0, mime TEXT NOT NULL DEFAULT '',
              in_library INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL,
              last_played INTEGER NOT NULL DEFAULT 0, play_count INTEGER NOT NULL DEFAULT 0,
              looked_up INTEGER NOT NULL DEFAULT 0, UNIQUE(source,key));
            CREATE TABLE IF NOT EXISTS playlists(
              id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS playlist_songs(
              playlist INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
              song INTEGER NOT NULL REFERENCES songs(id) ON DELETE CASCADE,
              added_at INTEGER NOT NULL, PRIMARY KEY(playlist,song));
            CREATE TABLE IF NOT EXISTS lyrics(
              song INTEGER PRIMARY KEY REFERENCES songs(id) ON DELETE CASCADE,
              plain TEXT NOT NULL, synced TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS translations(
              song INTEGER NOT NULL REFERENCES songs(id) ON DELETE CASCADE,
              lang TEXT NOT NULL, lines TEXT NOT NULL, PRIMARY KEY(song,lang));
            CREATE TABLE IF NOT EXISTS loudness(
              song INTEGER PRIMARY KEY REFERENCES songs(id) ON DELETE CASCADE,
              lufs REAL NOT NULL, peak REAL NOT NULL, seconds INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS account_likes(
              song INTEGER PRIMARY KEY REFERENCES songs(id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS settings(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        // Libraries from before playlists had covers of their own.
        if c.prepare("SELECT cover FROM playlists").is_err() {
            c.execute_batch("ALTER TABLE playlists ADD COLUMN cover TEXT NOT NULL DEFAULT ''")?;
        }
        Ok(Self(c))
    }

    /// Adds the song, or returns the one already there. Titles and covers the library has are kept.
    pub fn upsert(&self, source: Source, s: &NewSong, in_library: bool) -> Result<i64> {
        Ok(self.0.query_row(
            "INSERT INTO songs(source,key,title,artist,album,duration,art,size,mime,in_library,added_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(source,key) DO UPDATE SET
               in_library=MAX(in_library,excluded.in_library),
               art=CASE WHEN art='' THEN excluded.art ELSE art END,
               album=CASE WHEN album='' THEN excluded.album ELSE album END,
               duration=CASE WHEN duration=0 THEN excluded.duration ELSE duration END,
               size=MAX(size,excluded.size)
             RETURNING id",
            params![
                source.tag(),
                s.key,
                s.title,
                s.artist,
                s.album,
                s.duration,
                s.art,
                s.size,
                s.mime,
                in_library,
                now()
            ],
            |r| r.get(0),
        )?)
    }

    /// Many songs in one transaction, newest first in the order given.
    pub fn upsert_all(&self, source: Source, songs: &[NewSong], in_library: bool) -> Result<Vec<i64>> {
        let tx = self.0.unchecked_transaction()?;
        let mut ids = songs.iter().rev().map(|s| self.upsert(source, s, in_library)).collect::<Result<Vec<_>>>()?;
        tx.commit()?;
        ids.reverse();
        Ok(ids)
    }

    pub fn song(&self, id: i64) -> Option<Song> {
        self.0.query_row(&format!("SELECT {COLS} FROM songs s WHERE s.id=?1"), [id], song).optional().ok().flatten()
    }

    pub fn songs(&self, filter: Filter, sort: Sort) -> Result<Vec<Song>> {
        let order = match sort {
            Sort::Added => "s.added_at DESC, s.id DESC",
            Sort::Title => "s.title COLLATE NOCASE",
            Sort::Artist => "s.artist COLLATE NOCASE, s.album COLLATE NOCASE, s.title COLLATE NOCASE",
        };
        let run = |sql: String, p: &[&dyn rusqlite::ToSql]| -> Result<Vec<Song>> {
            Ok(self.0.prepare(&sql)?.query_map(p, song)?.collect::<rusqlite::Result<_>>()?)
        };
        let all = |cond: &str| format!("SELECT {COLS} FROM songs s WHERE {cond} ORDER BY {order}");
        match filter {
            Filter::All => run(all("s.in_library=1"), &[]),
            Filter::Liked => run(all("(s.liked=1 OR s.id IN (SELECT song FROM account_likes))"), &[]),
            Filter::Telegram => run(all("s.in_library=1 AND s.source='tg'"), &[]),
            Filter::Downloaded => run(all("s.downloaded=1"), &[]),
            Filter::Cached => {
                let kept = "s.path IS NOT NULL AND s.downloaded=0 AND s.source<>'file'";
                let order = if sort == Sort::Added { "s.last_played DESC" } else { order };
                run(format!("SELECT {COLS} FROM songs s WHERE {kept} ORDER BY {order}"), &[])
            }
            Filter::Recent => run(
                format!("SELECT {COLS} FROM songs s WHERE s.last_played>0 ORDER BY s.last_played DESC LIMIT 50"),
                &[],
            ),
            Filter::Album(a) => run(all("s.in_library=1 AND s.album=?1"), &[&a]),
            Filter::Artist(a) => run(all("s.in_library=1 AND s.artist=?1"), &[&a]),
            Filter::Playlist(p) => run(
                format!(
                    "SELECT {COLS} FROM playlist_songs p JOIN songs s ON s.id=p.song WHERE p.playlist=?1 ORDER BY p.added_at, p.rowid"
                ),
                &[&p],
            ),
        }
    }

    /// Each album or artist in the library.
    pub fn groups(&self, column: &str) -> Result<Vec<Group>> {
        let column = if column == "album" { "album" } else { "artist" };
        let sql = format!(
            "SELECT {column}, COUNT(*), MAX(art), MAX(added_at),
             CASE WHEN MIN(artist)=MAX(artist) THEN MIN(artist) ELSE 'Various Artists' END FROM songs WHERE in_library=1 AND {column}<>'' GROUP BY {column} ORDER BY {column} COLLATE NOCASE"
        );
        Ok(self
            .0
            .prepare(&sql)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// How many songs are in the library, from Telegram, and downloaded.
    pub fn counts(&self) -> (i64, i64, i64) {
        self.0
            .query_row(
                "SELECT COALESCE(SUM(in_library),0),
                 COALESCE(SUM(in_library=1 AND source='tg'),0), COALESCE(SUM(downloaded),0) FROM songs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap_or_default()
    }

    pub fn set_liked(&self, id: i64, liked: bool) -> Result<()> {
        self.0.execute("UPDATE songs SET liked=?2, in_library=MAX(in_library,?2) WHERE id=?1", params![id, liked])?;
        Ok(())
    }

    /// The songs liked in the YouTube account, by their ids, in place of those known before.
    pub fn set_account_likes(&self, songs: &[i64]) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        self.0.execute("DELETE FROM account_likes", [])?;
        let mut add = self.0.prepare("INSERT OR IGNORE INTO account_likes VALUES(?1)")?;
        for id in songs {
            add.execute([id])?;
        }
        drop(add);
        Ok(tx.commit()?)
    }

    pub fn account_likes(&self) -> HashSet<i64> {
        let read = || -> rusqlite::Result<_> {
            self.0.prepare("SELECT song FROM account_likes")?.query_map([], |r| r.get(0))?.collect()
        };
        read().unwrap_or_default()
    }

    /// The YouTube song with this key is no longer one of the account's likes.
    pub fn drop_account_like(&self, key: &str) -> Result<()> {
        self.0.execute(
            "DELETE FROM account_likes WHERE song IN (SELECT id FROM songs WHERE source='yt' AND key=?1)",
            [key],
        )?;
        Ok(())
    }

    /// Which song of YouTube's each song here was found to be; "-": none.
    pub fn on_youtube(&self) -> HashMap<i64, String> {
        let read = || -> rusqlite::Result<_> {
            self.0
                .prepare(
                    "SELECT CAST(substr(k,12) AS INTEGER), v FROM settings WHERE k LIKE 'on!_youtube:%' ESCAPE '!'",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        };
        read().unwrap_or_default()
    }

    pub fn add_to_library(&self, id: i64) -> Result<()> {
        self.0.execute("UPDATE songs SET in_library=1 WHERE id=?1", [id])?;
        Ok(())
    }

    /// The ids of every song in the library.
    pub fn in_library(&self) -> std::collections::HashSet<i64> {
        let read = |c: &Connection| -> rusqlite::Result<_> {
            c.prepare("SELECT id FROM songs WHERE in_library=1")?.query_map([], |r| r.get(0))?.collect()
        };
        read(&self.0).unwrap_or_default()
    }

    pub fn set_file(&self, id: i64, path: Option<&str>, downloaded: bool) -> Result<()> {
        self.0.execute(
            "UPDATE songs SET path=?2, downloaded=?3, in_library=MAX(in_library,?3) WHERE id=?1",
            params![id, path, downloaded],
        )?;
        Ok(())
    }

    pub fn cached_files(&self) -> Result<Vec<(i64, String)>> {
        let mut q = self.0.prepare(
            "SELECT id,path FROM songs WHERE path IS NOT NULL AND downloaded=0 AND source<>'file' ORDER BY last_played",
        )?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn played(&self, id: i64) -> Result<()> {
        self.0.execute("UPDATE songs SET last_played=?2, play_count=play_count+1 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    /// The songs played most, the most played first.
    pub fn favourites(&self, most: i64) -> Result<Vec<Song>> {
        let ids: Vec<i64> = self
            .0
            .prepare("SELECT id FROM songs WHERE play_count>0 ORDER BY play_count DESC, last_played DESC LIMIT ?1")?
            .query_map([most], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids.into_iter().filter_map(|id| self.song(id)).collect())
    }

    /// Library songs not played for a month, and liked ones never played. The order changes by the day.
    pub fn forgotten(&self, most: i64) -> Result<Vec<Song>> {
        let day = 24 * 60 * 60 * 1000;
        let ids: Vec<i64> = self
            .0
            .prepare(
                "SELECT id FROM songs WHERE in_library=1
                 AND (last_played BETWEEN 1 AND ?1 OR (last_played=0 AND liked=1))
                 ORDER BY (id * 7919 + ?2) % 1009, id LIMIT ?3",
            )?
            .query_map([now() - 30 * day, now() / day, most], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids.into_iter().filter_map(|id| self.song(id)).collect())
    }

    /// Takes the song out of the library. The file on disk is the caller's to remove.
    pub fn remove(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM songs WHERE id=?1", [id])?;
        Ok(())
    }

    /// Songs only seen in search or on Home: never played or kept, nor waiting in the saved queue.
    pub fn forget_unplayed_streams(&self) -> Result<()> {
        self.0.execute(
            "DELETE FROM songs WHERE in_library=0 AND liked=0 AND last_played=0 AND path IS NULL
             AND id NOT IN (SELECT song FROM account_likes)
             AND id NOT IN (SELECT value FROM json_each((SELECT v FROM settings WHERE k='queue'), '$.ids'))",
            [],
        )?;
        Ok(())
    }

    /// Songs with no cover that haven't been looked up yet.
    pub fn needing_info(&self) -> Result<Vec<Song>> {
        let sql =
            format!("SELECT {COLS} FROM songs s WHERE in_library=1 AND art='' AND looked_up=0 ORDER BY added_at DESC");
        Ok(self.0.prepare(&sql)?.query_map([], song)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_info(&self, id: i64, art: &str, album: &str) -> Result<()> {
        self.0.execute(
            "UPDATE songs SET looked_up=1, art=CASE WHEN ?2='' THEN art ELSE ?2 END,
             album=CASE WHEN album='' THEN ?3 ELSE album END WHERE id=?1",
            params![id, art, album],
        )?;
        Ok(())
    }

    pub fn playlists(&self) -> Result<Vec<(i64, String, i64, String)>> {
        let mut q = self.0.prepare(
            "SELECT p.id, p.name, COUNT(s.id), COALESCE(NULLIF(p.cover,''),MAX(s.art),'') FROM playlists p
             LEFT JOIN playlist_songs x ON x.playlist=p.id LEFT JOIN songs s ON s.id=x.song
             GROUP BY p.id ORDER BY p.created_at DESC, p.id DESC",
        )?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_playlist(&self, name: &str) -> Result<i64> {
        self.0.execute("INSERT INTO playlists(name,created_at) VALUES(?1,?2)", params![name, now()])?;
        Ok(self.0.last_insert_rowid())
    }

    /// The cover the user chose, or "".
    pub fn playlist_cover(&self, id: i64) -> String {
        self.0.query_row("SELECT cover FROM playlists WHERE id=?1", [id], |r| r.get(0)).unwrap_or_default()
    }

    pub fn set_playlist_cover(&self, id: i64, art: &str) -> Result<()> {
        self.0.execute("UPDATE playlists SET cover=?2 WHERE id=?1", params![id, art])?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM playlists WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn add_to_playlist(&self, playlist: i64, song: i64) -> Result<()> {
        self.0.execute("INSERT OR IGNORE INTO playlist_songs VALUES(?1,?2,?3)", params![playlist, song, now()])?;
        self.add_to_library(song)
    }

    pub fn remove_from_playlist(&self, playlist: i64, song: i64) -> Result<()> {
        self.0.execute("DELETE FROM playlist_songs WHERE playlist=?1 AND song=?2", params![playlist, song])?;
        Ok(())
    }

    pub fn lyrics(&self, song: i64) -> Option<(String, String)> {
        self.0
            .query_row("SELECT plain,synced FROM lyrics WHERE song=?1", [song], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_lyrics(&self, song: i64, plain: &str, synced: &str) -> Result<()> {
        // Translations belong to the words they were made from.
        if self.lyrics(song).is_some_and(|l| (l.0.as_str(), l.1.as_str()) != (plain, synced)) {
            self.0.execute("DELETE FROM translations WHERE song=?1", [song])?;
        }
        self.0.execute("INSERT OR REPLACE INTO lyrics VALUES(?1,?2,?3)", params![song, plain, synced])?;
        Ok(())
    }

    pub fn translation(&self, song: i64, lang: &str) -> Option<Vec<String>> {
        let text: String = self
            .0
            .query_row("SELECT lines FROM translations WHERE song=?1 AND lang=?2", params![song, lang], |r| r.get(0))
            .ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn set_translation(&self, song: i64, lang: &str, lines: &[String]) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO translations VALUES(?1,?2,?3)",
            params![song, lang, serde_json::to_string(lines)?],
        )?;
        Ok(())
    }

    pub fn loudness(&self, song: i64) -> Option<Loudness> {
        let read = |r: &Row| Ok(Loudness { lufs: r.get(0)?, peak: r.get(1)?, seconds: r.get(2)? });
        self.0.query_row("SELECT lufs,peak,seconds FROM loudness WHERE song=?1", [song], read).ok()
    }

    /// Keeps the measurement that heard more of the song.
    pub fn set_loudness(&self, song: i64, l: Loudness) -> Result<()> {
        self.0.execute(
            "INSERT INTO loudness VALUES(?1,?2,?3,?4) ON CONFLICT(song) DO UPDATE SET
             lufs=excluded.lufs, peak=excluded.peak, seconds=excluded.seconds WHERE excluded.seconds>=seconds",
            params![song, l.lufs, l.peak, l.seconds],
        )?;
        Ok(())
    }

    /// Names and cover typed in by hand.
    pub fn edit(&self, id: i64, title: &str, artist: &str, album: &str, art: &str) -> Result<()> {
        self.0.execute(
            "UPDATE songs SET title=?2, artist=?3, album=?4, art=?5, looked_up=1 WHERE id=?1",
            params![id, title, artist, album, art],
        )?;
        Ok(())
    }

    /// (times played, bytes)
    pub fn facts(&self, id: i64) -> (i64, i64) {
        self.0
            .query_row("SELECT play_count,size FROM songs WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap_or_default()
    }

    pub fn setting(&self, k: &str) -> Option<String> {
        self.0.query_row("SELECT v FROM settings WHERE k=?1", [k], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_setting(&self, k: &str, v: &str) -> Result<()> {
        self.0.execute("INSERT OR REPLACE INTO settings VALUES(?1,?2)", params![k, v])?;
        Ok(())
    }
}

/// What a locked setting starts with.
const LOCKED: &str = "locked:";

impl Db {
    /// A setting nobody else should read, such as a password: locked with this Windows account's key.
    pub fn secret(&self, k: &str) -> Option<String> {
        let kept = self.setting(k)?;
        let Some(locked) = kept.strip_prefix(LOCKED) else {
            // From the first trials, when it was kept as it is. The journal has it too until it's emptied.
            if !kept.is_empty() && self.set_secret(k, &kept).is_ok() {
                _ = self.0.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            }
            return Some(kept);
        };
        String::from_utf8(crate::addons::unlock(&STANDARD.decode(locked).ok()?).ok()?).ok()
    }

    pub fn set_secret(&self, k: &str, v: &str) -> Result<()> {
        if v.is_empty() {
            return self.set_setting(k, "");
        }
        self.set_setting(k, &format!("{LOCKED}{}", STANDARD.encode(crate::addons::lock(v.as_bytes())?)))
    }
}

/// Folds case, Arabic letter variants and diacritics, so differently written names still match.
pub fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{064B}'..='\u{0652}' | '\u{0640}' | '\u{0670}'))
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ى' | 'ئ' | 'ی' => 'ي',
            'ة' => 'ه',
            'ؤ' => 'و',
            'ک' | 'گ' => 'ك',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Db {
        Db::init(Connection::open_in_memory().unwrap()).unwrap()
    }
    fn new(key: &str, title: &str) -> NewSong {
        NewSong { key: key.into(), title: title.into(), artist: "A".into(), ..Default::default() }
    }

    #[test]
    fn syncing_twice_keeps_one_song_and_its_state() {
        let d = db();
        let a = d.upsert(Source::Telegram, &new("1:1", "x"), true).unwrap();
        d.set_liked(a, true).unwrap();
        d.set_info(a, "http://art", "Album").unwrap();
        let b = d.upsert(Source::Telegram, &new("1:1", "changed"), true).unwrap();
        assert_eq!(a, b);
        let s = d.song(a).unwrap();
        assert!(s.liked);
        assert_eq!((s.title.as_str(), s.album.as_str(), s.art.as_str()), ("x", "Album", "http://art"));
        assert!(d.needing_info().unwrap().is_empty());
    }

    #[test]
    fn streams_join_the_library_only_when_kept() {
        let d = db();
        let a = d.upsert(Source::YouTube, &new("v", "x"), false).unwrap();
        assert!(d.songs(Filter::All, Sort::Added).unwrap().is_empty());
        let p = d.create_playlist("P").unwrap();
        d.add_to_playlist(p, a).unwrap();
        assert_eq!(d.songs(Filter::All, Sort::Added).unwrap().len(), 1);
        assert_eq!(d.playlists().unwrap()[0].2, 1);
        d.remove(a).unwrap();
        assert_eq!(d.playlists().unwrap()[0].2, 0);
    }

    #[test]
    fn a_playlist_wears_the_cover_chosen_for_it() {
        let c = Connection::open_in_memory().unwrap();
        // As the first beta made it.
        c.execute_batch("CREATE TABLE playlists(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL); INSERT INTO playlists(name,created_at) VALUES('Old',1)").unwrap();
        let d = Db::init(c).unwrap();
        let song = d.upsert(Source::YouTube, &NewSong { art: "http://a".into(), ..new("v", "x") }, true).unwrap();
        d.add_to_playlist(1, song).unwrap();
        assert_eq!(d.playlists().unwrap()[0].3, "http://a");
        d.set_playlist_cover(1, "file:b").unwrap();
        assert_eq!((d.playlists().unwrap()[0].3.as_str(), d.playlist_cover(1).as_str()), ("file:b", "file:b"));
        d.set_playlist_cover(1, "").unwrap();
        assert_eq!(d.playlists().unwrap()[0].3, "http://a");
    }

    #[test]
    fn new_words_drop_the_old_translation() {
        let d = db();
        let s = d.upsert(Source::YouTube, &new("v", "x"), true).unwrap();
        d.set_lyrics(s, "one", "").unwrap();
        d.set_translation(s, "ar", &["واحد".into()]).unwrap();
        d.set_lyrics(s, "one", "").unwrap();
        assert!(d.translation(s, "ar").is_some());
        d.set_lyrics(s, "two", "").unwrap();
        assert!(d.translation(s, "ar").is_none());
    }

    #[test]
    fn a_sync_lists_newest_first() {
        let d = db();
        let ids =
            d.upsert_all(Source::Telegram, &[new("1:3", "new"), new("1:2", "mid"), new("1:1", "old")], true).unwrap();
        let shown: Vec<_> = d.songs(Filter::Telegram, Sort::Added).unwrap().iter().map(|s| s.id).collect();
        assert_eq!(ids, shown);
    }

    #[test]
    fn arabic_spellings_match() {
        assert_eq!(fold("أُغنيّة"), fold("اغنيه"));
        assert_eq!(fold("ABC"), "abc");
    }

    #[test]
    fn songs_waiting_in_the_queue_survive_a_restart() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.forget_unplayed_streams().unwrap();
        let songs: Vec<NewSong> = ["a", "b"]
            .iter()
            .map(|k| NewSong { key: k.to_string(), title: k.to_string(), ..Default::default() })
            .collect();
        let ids = db.upsert_all(Source::YouTube, &songs, false).unwrap();
        db.set_setting("queue", &format!("{{\"ids\":[{}],\"at\":0}}", ids[1])).unwrap();
        db.forget_unplayed_streams().unwrap();
        assert!(db.song(ids[0]).is_none() && db.song(ids[1]).is_some());
    }

    #[test]
    fn secrets_cant_be_read_in_the_file() {
        let path = std::env::temp_dir().join(format!("telemusic-secret-{}.db", std::process::id()));
        let d = Db::open(&path).unwrap();
        // One from before they were locked is taken over.
        d.set_setting("api_hash", "0123456789abcdef-hash").unwrap();
        for _ in 0..2 {
            assert_eq!(d.secret("api_hash").as_deref(), Some("0123456789abcdef-hash"));
        }
        assert!(d.setting("api_hash").unwrap().starts_with(LOCKED));
        d.set_secret("tg_proxy", "").unwrap();
        assert_eq!((d.secret("tg_proxy").as_deref(), d.secret("nothing")), (Some(""), None));
        for end in ["db", "db-wal"] {
            let kept = std::fs::read(path.with_extension(end)).unwrap_or_default();
            assert!(!kept.windows(16).any(|w| w == b"0123456789abcdef"), "{end}");
        }
        drop(d);
        std::fs::remove_file(path).unwrap();
    }
}
