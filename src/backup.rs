//! The library in one zip, in the phone app's own format, so a backup from either opens in both.
//! The music itself isn't in it. Restoring adds to the library and never removes.
use crate::db::{Db, NewSong, Source, fold, now};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::Path,
};

const FORMAT: &str = "telemusic-backup";
const ENTRY: &str = "library.json";
const MAX_BYTES: u64 = 256 << 20;

#[derive(Debug, Default, PartialEq)]
pub struct Restored {
    pub songs: usize,
    pub playlists: usize,
    /// Songs whose file or source isn't on this PC.
    pub skipped: usize,
}

/// The id the phone app gives a YouTube song or a file: Java's string hash, made negative.
fn stable_id(text: &str) -> i64 {
    let hash = text.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32));
    -(hash as i64).abs()
}

/// TDLib counts messages in steps of 2^20, Telegram itself in ones.
const TDLIB: i64 = 1 << 20;

pub fn save(db: &Db, to: &Path) -> Result<(usize, usize)> {
    let mut ids: HashMap<i64, i64> = HashMap::new();
    let mut songs = vec![];
    let mut q = db.0.prepare(
        "SELECT id,source,key,title,artist,album,duration,art,liked,looked_up,added_at,last_played,play_count,size,mime
         FROM songs WHERE in_library=1 ORDER BY added_at",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (source, key): (String, String) = (r.get(1)?, r.get(2)?);
        let mut s = json!({
            "title": r.get::<_, String>(3)?, "artist": r.get::<_, String>(4)?, "duration": r.get::<_, i64>(6)?,
            "favorite": r.get::<_, bool>(8)?, "enriched": r.get::<_, bool>(9)?, "addedAt": r.get::<_, i64>(10)?,
            "lastPlayedAt": r.get::<_, i64>(11)?, "playCount": r.get::<_, i64>(12)?,
        });
        for (name, i) in [("album", 5), ("art", 7), ("mime", 14)] {
            let v: String = r.get(i)?;
            // Pictures kept as files stay on this PC.
            if !v.is_empty() && !(name == "art" && !v.starts_with("http")) {
                s[name] = v.into();
            }
        }
        let size: i64 = r.get(13)?;
        if size > 0 {
            s["sizeBytes"] = size.into();
        }
        let id = match source.as_str() {
            "yt" => {
                s["kind"] = "youtube".into();
                s["youtubeVideoId"] = key.as_str().into();
                stable_id(&format!("yt:{key}"))
            }
            "tg" => {
                let Some((chat, message)) =
                    key.split_once(':').and_then(|(c, m)| Some((c.parse::<i64>().ok()?, m.parse::<i64>().ok()?)))
                else {
                    continue;
                };
                s["kind"] = "telegram".into();
                s["chatId"] = chat.into();
                message * TDLIB
            }
            _ => {
                s["kind"] = "local".into();
                s["localUri"] = key.as_str().into();
                stable_id(&key)
            }
        };
        s["id"] = id.into();
        ids.insert(r.get(0)?, id);
        songs.push(s);
    }
    let mut playlists = vec![];
    for (list, name, ..) in db.playlists()? {
        let created: i64 = db.0.query_row("SELECT created_at FROM playlists WHERE id=?1", [list], |r| r.get(0))?;
        let mut q =
            db.0.prepare("SELECT song,added_at FROM playlist_songs WHERE playlist=?1 ORDER BY added_at,rowid")?;
        let entries: Vec<(i64, i64)> =
            q.query_map([list], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let entries: Vec<Value> =
            entries.iter().filter_map(|(s, at)| Some(json!({"id": ids.get(s)?, "addedAt": at}))).collect();
        let mut p =
            json!({"id": list, "name": name, "createdAt": created, "hiddenFromTracks": false, "songs": entries});
        // A cover taken from one of its songs. A picture of the user's own stays on this PC.
        let cover = db.playlist_cover(list);
        let of = songs.iter().find(|s| !cover.is_empty() && s["art"] == cover.as_str());
        if let Some(song) = of.filter(|s| entries.iter().any(|e| e["id"] == s["id"])) {
            p["coverSongId"] = song["id"].clone();
        }
        playlists.push(p);
    }
    let mut lyrics = vec![];
    let mut q = db.0.prepare("SELECT song,plain,synced FROM lyrics")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(id) = ids.get(&r.get(0)?) {
            let mut l = json!({"id": id});
            for (name, i) in [("plain", 1), ("synced", 2)] {
                let v: String = r.get(i)?;
                if !v.is_empty() {
                    l[name] = v.into();
                }
            }
            lyrics.push(l);
        }
    }
    let counts = (songs.len(), playlists.len());
    let root = json!({
        "format": FORMAT, "version": 1, "createdAt": now(), "lastSyncedChatId": 0,
        "songs": songs, "playlists": playlists, "pinnedYouTubePlaylists": [], "lyrics": lyrics,
        "spotify": {"links": [], "matches": [], "missing": []},
    });
    // Written beside it first, so a full disk can't leave half a backup under the real name.
    let part = to.with_extension("part");
    let mut zip = zip::ZipWriter::new(File::create(&part)?);
    zip.start_file(ENTRY, zip::write::SimpleFileOptions::default())?;
    zip.write_all(&serde_json::to_vec(&root)?)?;
    zip.finish()?.sync_all()?;
    std::fs::rename(&part, to)?;
    Ok(counts)
}

fn read(from: &Path) -> Result<Value> {
    let mut zip = zip::ZipArchive::new(File::open(from)?).ok().context("This isn't a TeleMusic backup")?;
    let mut text = vec![];
    let entry = zip.by_name(ENTRY).ok().context("This isn't a TeleMusic backup")?;
    entry.take(MAX_BYTES).read_to_end(&mut text)?;
    let root: Value = serde_json::from_slice(&text).ok().context("This backup is damaged")?;
    if root["format"] != FORMAT {
        bail!("This isn't a TeleMusic backup");
    }
    if root["version"].as_i64().unwrap_or(0) > 1 {
        bail!("This backup is from a newer TeleMusic. Update the app first.");
    }
    Ok(root)
}

fn is_video(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether the song's file is on this PC. A path on another computer is only looked at if the
/// library has it already: the look alone would sign in there with this Windows account.
fn is_here(db: &Db, path: &str) -> bool {
    let away = path.replace('/', "\\").starts_with(r"\\");
    let known = || db.0.query_row("SELECT 1 FROM songs WHERE source='file' AND key=?1", [path], |_| Ok(())).is_ok();
    (!away || known()) && Path::new(path).is_file()
}

pub fn restore(db: &Db, from: &Path) -> Result<Restored> {
    let root = read(from)?;
    let tx = db.0.unchecked_transaction()?;
    let mut done = Restored::default();
    let mut ids: HashMap<i64, i64> = HashMap::new();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let name = |title: &str, artist: &str| fold(&format!("{}\n{}", title.trim(), artist.trim()));
    let mut by_name: HashMap<String, i64> = HashMap::new();
    for s in db.songs(crate::db::Filter::All, crate::db::Sort::Added)? {
        by_name.insert(name(&s.title, &s.artist), s.id);
    }
    for b in root["songs"].as_array().into_iter().flatten() {
        let Some(old) = b["id"].as_i64() else { continue };
        let art = text(&b["art"]);
        let mut new = NewSong {
            key: String::new(),
            title: text(&b["title"]),
            artist: text(&b["artist"]),
            album: text(&b["album"]),
            duration: b["duration"].as_i64().unwrap_or(0),
            art: if art.starts_with("http") { art } else { String::new() },
            size: b["sizeBytes"].as_i64().unwrap_or(0),
            mime: text(&b["mime"]),
        };
        let chat = b["chatId"].as_i64().or(root["lastSyncedChatId"].as_i64()).filter(|c| *c != 0);
        let mut file = None;
        let source = match b["kind"].as_str() {
            Some("youtube") if is_video(&text(&b["youtubeVideoId"])) => {
                new.key = text(&b["youtubeVideoId"]);
                Some(Source::YouTube)
            }
            Some("telegram") if chat.is_some() && old > 0 => {
                new.key = format!("{}:{}", chat.unwrap(), old / TDLIB);
                Some(Source::Telegram)
            }
            Some("local") if is_here(db, &text(&b["localUri"])) => {
                new.key = text(&b["localUri"]);
                file = Some(new.key.clone());
                Some(Source::File)
            }
            _ => None,
        };
        let id = match source {
            Some(source) => db.upsert(source, &new, true)?,
            // The same song from somewhere else stands in for it.
            None => match by_name.get(&name(&new.title, &new.artist)) {
                Some(id) => *id,
                None => {
                    done.skipped += 1;
                    continue;
                }
            },
        };
        if let Some(path) = file {
            db.set_file(id, Some(&path), false)?;
        }
        db.0.execute(
            "UPDATE songs SET title=?2, artist=?3, album=CASE WHEN ?4='' THEN album ELSE ?4 END, art=CASE WHEN ?5='' THEN art ELSE ?5 END,
             liked=MAX(liked,?6), added_at=MIN(added_at,?7), last_played=MAX(last_played,?8), play_count=MAX(play_count,?9) WHERE id=?1",
            params![
                id, new.title, new.artist, new.album, new.art, b["favorite"].as_bool().unwrap_or(false),
                b["addedAt"].as_i64().unwrap_or_else(now), b["lastPlayedAt"].as_i64().unwrap_or(0), b["playCount"].as_i64().unwrap_or(0)
            ],
        )?;
        ids.insert(old, id);
        done.songs += 1;
    }
    for l in root["lyrics"].as_array().into_iter().flatten() {
        if let Some(id) = l["id"].as_i64().and_then(|i| ids.get(&i)) {
            db.set_lyrics(*id, &text(&l["plain"]), &text(&l["synced"]))?;
        }
    }
    let mut have: HashMap<String, i64> =
        db.playlists()?.into_iter().map(|p| (p.1.trim().to_lowercase(), p.0)).collect();
    for p in root["playlists"].as_array().into_iter().flatten() {
        let title = text(&p["name"]);
        let list = match have.get(&title.trim().to_lowercase()) {
            Some(id) => *id,
            None => {
                let id = db.create_playlist(&title)?;
                db.0.execute(
                    "UPDATE playlists SET created_at=?2 WHERE id=?1",
                    params![id, p["createdAt"].as_i64().unwrap_or_else(now)],
                )?;
                have.insert(title.trim().to_lowercase(), id);
                id
            }
        };
        for e in p["songs"].as_array().into_iter().flatten() {
            if let Some(id) = e["id"].as_i64().and_then(|i| ids.get(&i)) {
                db.0.execute(
                    "INSERT OR IGNORE INTO playlist_songs VALUES(?1,?2,?3)",
                    params![list, id, e["addedAt"].as_i64().unwrap_or_else(now)],
                )?;
            }
        }
        if let Some(song) = p["coverSongId"].as_i64().and_then(|i| ids.get(&i)).and_then(|id| db.song(*id))
            && db.playlist_cover(list).is_empty()
        {
            db.set_playlist_cover(list, &song.art)?;
        }
        done.playlists += 1;
    }
    tx.commit()?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Filter, Sort};

    fn place(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("telemusic-{}-{name}", std::process::id()))
    }
    fn db(name: &str) -> Db {
        let p = place(name);
        _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }
    fn new(key: &str, title: &str) -> NewSong {
        NewSong {
            key: key.into(),
            title: title.into(),
            artist: "A".into(),
            art: "https://x/y".into(),
            duration: 9,
            ..Default::default()
        }
    }

    #[test]
    fn comes_back_the_same() {
        let (a, zip) = (db("backup-a.db"), place("backup.zip"));
        let y = a.upsert(Source::YouTube, &new("vid", "أغنية"), true).unwrap();
        let t = a.upsert(Source::Telegram, &new("-1001:77", "t"), true).unwrap();
        a.upsert(Source::File, &new("C:\\gone.mp3", "gone"), true).unwrap();
        a.upsert(Source::YouTube, &new("seen", "only seen"), false).unwrap();
        a.set_liked(t, true).unwrap();
        a.set_lyrics(y, "p", "[00:01.00]s").unwrap();
        let list = a.create_playlist("قائمة").unwrap();
        a.add_to_playlist(list, t).unwrap();
        a.add_to_playlist(list, y).unwrap();
        a.0.execute("UPDATE songs SET art='https://x/own' WHERE id=?1", [y]).unwrap();
        a.set_playlist_cover(list, "https://x/own").unwrap();
        assert_eq!(save(&a, &zip).unwrap(), (3, 1));

        let b = db("backup-b.db");
        for _ in 0..2 {
            // Twice: the second time changes nothing.
            assert_eq!(restore(&b, &zip).unwrap(), Restored { songs: 2, playlists: 1, skipped: 1 });
            let songs = b.songs(Filter::All, Sort::Title).unwrap();
            assert_eq!(
                songs.iter().map(|s| (s.key.as_str(), s.liked)).collect::<Vec<_>>(),
                [("-1001:77", true), ("vid", false)]
            );
            assert_eq!(b.lyrics(songs[1].id).unwrap().1, "[00:01.00]s");
            let p = b.playlists().unwrap();
            assert_eq!((p.len(), p[0].1.as_str(), b.playlist_cover(p[0].0).as_str()), (1, "قائمة", "https://x/own"));
            let order: Vec<_> =
                b.songs(Filter::Playlist(p[0].0), Sort::Added).unwrap().into_iter().map(|s| s.key).collect();
            assert_eq!(order, ["-1001:77", "vid"]);
        }
        std::fs::write(&zip, b"no").unwrap();
        assert!(restore(&b, &zip).is_err());
        _ = std::fs::remove_file(zip);
    }

    #[test]
    fn ids_match_the_phone_app() {
        // Java defines hashCode as s[0]*31^(n-1) + ... in 32 bits.
        let by_hand = "yt:abc".chars().fold(0i64, |h, c| h * 31 + c as i64) as i32;
        assert_eq!(stable_id("yt:abc"), -(by_hand as i64).abs());
    }

    #[test]
    fn a_strangers_backup_reaches_nothing_else() {
        let (d, zip) = (db("backup-bad.db"), place("backup-bad.zip"));
        let root = json!({"format": FORMAT, "version": 1, "songs": [
            {"id": 1, "kind": "local", "localUri": r"\\evil.example\share\a.mp3", "title": "a"},
            {"id": 2, "kind": "local", "localUri": "//evil.example/share/b.mp3", "title": "b"},
            {"id": 3, "kind": "youtube", "youtubeVideoId": "../../x", "title": "c"},
            {"id": 4, "kind": "youtube", "youtubeVideoId": "", "title": "d"},
        ]});
        let mut out = zip::ZipWriter::new(File::create(&zip).unwrap());
        out.start_file(ENTRY, zip::write::SimpleFileOptions::default()).unwrap();
        out.write_all(&serde_json::to_vec(&root).unwrap()).unwrap();
        out.finish().unwrap();
        let r = restore(&d, &zip).unwrap();
        assert_eq!((r.songs, r.skipped), (0, 4));
        std::fs::remove_file(zip).unwrap();
    }
}
