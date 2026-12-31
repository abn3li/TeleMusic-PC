//! Playlists by their link: YouTube's as they are, Spotify's public ones by finding each song.
use crate::{
    db::{NewSong, fold},
    lyrics::clean,
    youtube,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, PartialEq)]
pub enum Link {
    Spotify(String),
    YouTube(String),
}

pub fn parse(text: &str) -> Result<Link> {
    let text = text.trim();
    let id = |s: &str| s.chars().take_while(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect::<String>();
    if text.contains("spotify.com/") || text.starts_with("spotify:") {
        for kind in ["playlist", "album"] {
            for mark in [format!("{kind}/"), format!("{kind}:")] {
                if let Some((_, rest)) = text.split_once(&mark) {
                    return Ok(Link::Spotify(format!("{kind}/{}", id(rest))));
                }
            }
        }
        bail!("Paste the link of a Spotify playlist or album.");
    }
    if (text.contains("youtube.com/") || text.contains("youtu.be/"))
        && let Some((_, rest)) = text.split_once("list=")
    {
        return Ok(Link::YouTube(id(rest)));
    }
    bail!("Paste a Spotify or YouTube playlist link.")
}

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub seconds: i64,
}

/// The name and songs of a public Spotify playlist or album, as its embedded player lists them.
pub async fn spotify(http: &reqwest::Client, path: &str) -> Result<(String, Vec<Track>)> {
    let r = http.get(format!("https://open.spotify.com/embed/{path}")).timeout(Duration::from_secs(20)).send().await?;
    let page = r.error_for_status()?.text().await?;
    let data = page
        .split_once("id=\"__NEXT_DATA__\"")
        .and_then(|(_, r)| r.split_once('>'))
        .and_then(|(_, r)| r.split_once("</script>"))
        .context("Spotify's page couldn't be read")?;
    tracks(&serde_json::from_str(data.0)?)
}

fn tracks(v: &Value) -> Result<(String, Vec<Track>)> {
    let e = &v["props"]["pageProps"]["state"]["data"]["entity"];
    let list =
        e["trackList"].as_array().context("This playlist is private or gone. Only public ones can be imported.")?;
    let text = |v: &Value| v.as_str().unwrap_or_default().replace('\u{a0}', " ");
    let songs = list.iter().map(|t| Track {
        title: text(&t["title"]),
        artist: text(&t["subtitle"]),
        seconds: t["duration"].as_i64().unwrap_or(0) / 1000,
    });
    Ok((text(&e["name"]), songs.filter(|t| !t.title.is_empty()).collect()))
}

/// The same recording on YouTube Music, if it's clearly there.
pub async fn find(http: &reqwest::Client, t: &Track) -> Result<Option<NewSong>> {
    let artist = t.artist.split(',').next().unwrap_or_default();
    let found = youtube::look_up(http, &format!("{artist} {}", clean(&t.title))).await?;
    Ok(pick(found, t))
}

fn pick(found: Vec<NewSong>, t: &Track) -> Option<NewSong> {
    let plain = |s: &str| fold(&clean(s)).chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let title = plain(&t.title);
    let near = |s: &NewSong, by: i64| (s.duration - t.seconds).abs() <= by;
    let named = |s: &NewSong| {
        let other = plain(&s.title);
        !other.is_empty() && (other.contains(&title) || title.contains(&other))
    };
    let best = found
        .iter()
        .position(|s| near(s, 3) && named(s))
        .or_else(|| found.iter().position(|s| near(s, 12) && named(s)));
    // Arabic names are often spelled in Latin letters on one side only: there the length decides.
    let best = best
        .or_else(|| found.iter().take(3).position(|s| near(s, 2) && title.is_ascii() != plain(&s.title).is_ascii()));
    best.and_then(|i| found.into_iter().nth(i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_links() {
        assert_eq!(
            parse("https://open.spotify.com/playlist/37i9dQ?si=x").unwrap(),
            Link::Spotify("playlist/37i9dQ".into())
        );
        assert_eq!(parse("https://open.spotify.com/intl-ar/album/1a2B").unwrap(), Link::Spotify("album/1a2B".into()));
        assert_eq!(
            parse("https://music.youtube.com/playlist?list=PL_a-1&x=1").unwrap(),
            Link::YouTube("PL_a-1".into())
        );
        for bad in ["", "hello", "https://open.spotify.com/track/1", "https://evil.com/?list=x"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn picks_the_same_recording() {
        let s = |title: &str, duration| NewSong { title: title.into(), duration, ..Default::default() };
        let t = Track { title: "Song (feat. B)".into(), artist: "A".into(), seconds: 200 };
        let got = pick(vec![s("Song live", 290), s("Other", 200), s("Song", 201)], &t).unwrap();
        assert_eq!((got.title.as_str(), got.duration), ("Song", 201));
        assert!(pick(vec![s("Other", 200)], &t).is_none());
    }

    // Asks Spotify and YouTube: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_spotify_playlist() {
        let http = reqwest::Client::new();
        let (name, list) = spotify(&http, "playlist/37i9dQZF1DXcBWIGoYBM5M").await.unwrap();
        println!("{name}: {} songs", list.len());
        assert!(list.len() > 20 && list[0].seconds > 60);
        let mut hits = 0;
        for t in list.iter().take(6) {
            let f = find(&http, t).await.unwrap();
            println!("{} / {} -> {:?}", t.artist, t.title, f.as_ref().map(|f| (&f.artist, &f.title)));
            hits += f.is_some() as u32;
        }
        assert!(hits >= 5, "{hits} of 6");
    }
}
