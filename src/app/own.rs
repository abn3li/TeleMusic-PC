//! Songs the library has from Telegram or this PC that YouTube Music has too. The library's own plays first.
use super::{Core, downloads::here};
use crate::{
    addons::same_song,
    db::{Filter, Song, Sort, Source, fold},
};
use std::collections::{HashMap, HashSet};

/// Two copies of a song may differ this many seconds in length.
const NEAR: i64 = 5;
/// And this many when the file doesn't say whose it is.
const NEARER: i64 = 2;

/// The start of a title, before what stores add to it. Songs with other starts needn't be compared.
pub fn start_of(title: &str) -> String {
    let title = fold(title);
    let ends = ["(", "[", " - ", " feat", " ft"].iter().filter_map(|e| title.find(e));
    let start = &title[..ends.min().unwrap_or(title.len())];
    let letters = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    Some(letters(start)).filter(|s| !s.is_empty()).unwrap_or_else(|| letters(&title))
}

/// The library's songs from elsewhere than YouTube, by the start of their titles.
pub struct Own(HashMap<String, Vec<Song>>);

impl Own {
    pub fn of(songs: Vec<Song>) -> Self {
        let mut by_start: HashMap<String, Vec<Song>> = HashMap::new();
        for s in songs.into_iter().filter(|s| s.source != Source::YouTube) {
            by_start.entry(start_of(&s.title)).or_default().push(s);
        }
        Self(by_start)
    }

    /// The library's copy of a YouTube song, the nearest in length. `known`: what each was found to be there.
    pub fn copy(&self, song: &Song, known: &HashMap<i64, String>) -> Option<&Song> {
        let apart = |s: &Song| (s.duration - song.duration).abs();
        let fits = |s: &&Song| {
            if let Some(key) = known.get(&s.id) {
                return *key == song.key;
            }
            let timed = s.duration > 0 && song.duration > 0;
            if matches!(s.artist.as_str(), "" | "Unknown artist") {
                return timed && apart(s) <= NEARER && same_song(&s.title, "one", &song.title, "one");
            }
            (!timed || apart(s) <= NEAR) && same_song(&s.title, &s.artist, &song.title, &song.artist)
        };
        self.0.get(&start_of(&song.title))?.iter().filter(fits).min_by_key(|s| apart(s))
    }
}

impl Core {
    /// The library's own songs that can play now.
    pub fn own_songs(&self) -> Own {
        let mut songs = self.db.songs(Filter::All, Sort::Added).unwrap_or_default();
        songs.retain(|s| here(s) || (s.source == Source::Telegram && self.tg.is_some() && !self.offline));
        Own::of(songs)
    }

    /// These songs, each from Telegram or this PC where the library has it. `first` is asked about before the rest.
    pub fn own_first(&mut self, mut ids: Vec<i64>, first: usize) -> Vec<i64> {
        let own = self.own_songs();
        if own.0.is_empty() {
            return ids;
        }
        let known = self.db.on_youtube();
        // A song isn't put in a list twice.
        let mut taken: HashSet<i64> = ids.iter().copied().collect();
        let order = (first..ids.len()).chain(0..first.min(ids.len()));
        for i in order {
            let Some(song) = self.db.song(ids[i]).filter(|s| s.source == Source::YouTube && !s.downloaded) else {
                continue;
            };
            let Some(copy) = own.copy(&song, &known).filter(|c| !taken.contains(&c.id)) else { continue };
            taken.insert(copy.id);
            self.instead_of.insert(copy.id, song.id);
            // Its YouTube copy plays when Telegram can't, so it's the very one that was chosen.
            if !known.contains_key(&copy.id) && !matches!(copy.artist.as_str(), "" | "Unknown artist") {
                self.found_on_youtube(copy.id, &song.key);
            }
            ids[i] = copy.id;
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: i64, source: Source, key: &str, title: &str, artist: &str, duration: i64) -> Song {
        Song {
            id,
            source,
            key: key.into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration,
            art: String::new(),
            path: None,
            downloaded: false,
            liked: false,
            mime: String::new(),
        }
    }

    #[test]
    fn the_librarys_copy_is_found() {
        let own = Own::of(vec![
            song(1, Source::Telegram, "1:1", "Kite (Remastered 2011)", "Someone", 201),
            song(2, Source::Telegram, "1:2", "Boat", "Unknown artist", 180),
            song(3, Source::Telegram, "1:3", "Sea (Live)", "Someone", 240),
            song(4, Source::File, "c", "Rain", "Someone & Other", 100),
            song(5, Source::Telegram, "1:5", "Hill", "Someone", 150),
        ]);
        let known = HashMap::from([(5, "-".to_owned())]);
        let copy =
            |title, artist, time| own.copy(&song(9, Source::YouTube, "y", title, artist, time), &known).map(|s| s.id);
        assert_eq!(copy("Kite", "Someone", 199), Some(1));
        assert_eq!(copy("Kite", "Someone", 260), None);
        assert_eq!(copy("Kite", "Another", 201), None);
        assert_eq!(copy("Boat", "Someone", 181), Some(2));
        assert_eq!(copy("Boat", "Someone", 185), None);
        assert_eq!(copy("Sea", "Someone", 240), None);
        assert_eq!(copy("Rain", "Someone", 0), Some(4));
        // The user said this one isn't the same.
        assert_eq!(copy("Hill", "Someone", 150), None);
    }
}
