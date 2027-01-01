//! The library's songs and cards as the window wants them.
use crate::{
    Card, SongRow,
    db::{Song, Source},
    youtube,
};
use slint::{ModelRc, VecModel};
use std::rc::Rc;

/// "3:07".
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A song as a row in the window.
pub fn row(s: &Song) -> SongRow {
    SongRow {
        id: s.id as i32,
        title: s.title.as_str().into(),
        artist: s.artist.as_str().into(),
        album: s.album.as_str().into(),
        time: if s.duration > 0 { clock(s.duration as u64 * 1000).into() } else { "".into() },
        art: s.art.as_str().into(),
        liked: s.liked,
        downloaded: s.downloaded,
        selected: false,
        mark: "".into(),
        hide: false,
        twin: false,
        source: match s.source {
            Source::Telegram => "telegram",
            Source::YouTube => "youtube",
            Source::File => "file",
        }
        .into(),
    }
}

/// "9 songs, 24 min".
pub fn length_of(songs: &[Song]) -> String {
    let (n, minutes) = (songs.len(), songs.iter().map(|s| s.duration.max(0)).sum::<i64>() / 60);
    let count = match n {
        0 => return String::new(),
        1 => "1 song".to_owned(),
        n => format!("{n} songs"),
    };
    // A total that leaves songs out would mislead.
    match minutes {
        _ if songs.iter().any(|s| s.duration <= 0) => count,
        0 => count,
        m if m < 60 => format!("{count}, {m} min"),
        m => format!("{count}, {} h {} min", m / 60, m % 60),
    }
}

/// A list the window can show.
pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

pub fn card(c: youtube::Card) -> Card {
    Card {
        id: c.id.into(),
        params: c.params.into(),
        title: c.title.into(),
        subtitle: c.subtitle.into(),
        art: c.art.into(),
        round: c.artist,
        pinned: false,
        hide: false,
        icon: "".into(),
    }
}
