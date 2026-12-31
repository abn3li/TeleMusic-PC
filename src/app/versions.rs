//! YouTube has many songs twice: the song itself and its music video, which often runs longer.
//! As in the phone app, a video's song plays in its place. Each is looked up once.
use super::Core;
use crate::{
    addons,
    db::{Song, Source},
    youtube::{self, AudioLink, Version},
};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How long a song may wait to hear whether it's a video.
const WAIT: Duration = Duration::from_secs(4);
/// A video without a song is asked about again after a day: a search doesn't always bring it.
const ALONE: u64 = 24 * 3600;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn written(v: &Version) -> String {
    match v {
        Version::Song => "=".into(),
        Version::Alone => format!("~{}", now()),
        Version::Of(key, seconds) => format!("{key} {seconds}"),
    }
}

fn read(t: &str) -> Option<Version> {
    match (t, t.strip_prefix('~')) {
        ("=", _) => Some(Version::Song),
        (_, Some(at)) => (now().saturating_sub(at.parse().ok()?) < ALONE).then_some(Version::Alone),
        _ => t.split_once(' ').and_then(|(k, s)| Some(Version::Of(k.into(), s.parse().ok()?))),
    }
}

impl Core {
    /// What is known about a YouTube song; None before it was looked up.
    pub fn version(&self, song: &Song) -> Option<Version> {
        if song.source != Source::YouTube {
            return Some(Version::Song);
        }
        read(&self.db.setting(&format!("version:{}", song.key))?)
    }

    /// The YouTube id that plays for the song.
    pub fn plays(&self, song: &Song) -> String {
        match self.version(song) {
            Some(Version::Of(key, _)) => key,
            _ => song.key.clone(),
        }
    }

    /// The song with the length of what plays for it.
    pub fn as_played(&self, mut song: Song) -> Song {
        if let Some(Version::Of(_, seconds)) = self.version(&song)
            && seconds > 0
            && !song.downloaded
        {
            song.duration = seconds;
        }
        song
    }

    pub fn keep_version(&self, key: &str, v: &Version) {
        _ = self.db.set_setting(&format!("version:{key}"), &written(v));
    }

    /// Looks up a song that plays from a file kept before this was known. If that's a video's, the
    /// file is given up, and the next time the song itself plays.
    pub fn check_kept(&mut self, song: &Song) {
        let copy = song.path.as_deref().is_some_and(addons::is_copy);
        if self.version(song).is_some() || self.offline || song.downloaded || copy {
            return;
        }
        let (http, song) = (self.http.clone(), song.clone());
        self.spawn(async move { (youtube::version(&http, &song).await, song) }, |c, (v, song)| {
            let Ok(v) = v else { return };
            c.keep_version(&song.key, &v);
            let kept = c.db.song(song.id).filter(|s| !s.downloaded).and_then(|s| s.path);
            if let (Version::Of(..), Some(path)) = (v, kept.filter(|p| !addons::is_copy(p))) {
                _ = std::fs::remove_file(Path::new(&path));
                _ = c.db.set_file(song.id, None, false);
            }
        });
    }
}

/// The sound of the song: of its song version when `known` isn't yet clear and it's a video. Both
/// are asked at once, so what is a song already loses no time.
pub async fn link(
    http: &reqwest::Client,
    song: &Song,
    known: Option<Version>,
) -> anyhow::Result<(String, AudioLink, Option<Version>)> {
    match known {
        Some(Version::Of(key, _)) => {
            let link = youtube::audio_link(http, &key).await?;
            Ok((key, link, None))
        }
        Some(_) => Ok((song.key.clone(), youtube::audio_link(http, &song.key).await?, None)),
        None => {
            let own = youtube::audio_link(http, &song.key);
            let version = async { tokio::time::timeout(WAIT, youtube::version(http, song)).await.ok()?.ok() };
            tokio::pin!(own);
            tokio::pin!(version);
            let (v, own_link) = tokio::select! {
                v = &mut version => (v, None),
                l = &mut own => (version.await, Some(l)),
            };
            if let Some(Version::Of(key, _)) = &v
                && let Ok(link) = youtube::audio_link(http, key).await
            {
                return Ok((key.clone(), link, v));
            }
            let link = match own_link {
                Some(l) => l?,
                None => own.await?,
            };
            // One whose song wouldn't play is asked about again.
            Ok((song.key.clone(), link, v.filter(|v| !matches!(v, Version::Of(..)))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_found_is_remembered() {
        for v in [Version::Song, Version::Alone, Version::Of("abc-_1".into(), 219)] {
            assert_eq!(read(&written(&v)), Some(v));
        }
        assert_eq!(read(&format!("~{}", now() - ALONE - 1)), None);
    }
}
