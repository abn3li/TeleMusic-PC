//! Tells YouTube which songs were heard, the way its own site does: a play once 30 seconds were
//! listened to, then how much of it was. Only for a signed-in account, and only while it's wanted.
use crate::{
    Core,
    account::{self, Session},
    db::Source,
    youtube,
};
use anyhow::{Context, Result, bail};
use rand::Rng;
use serde_json::Value;
use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const LEAST: Duration = Duration::from_secs(30);

/// Where a play's reports go.
#[derive(Debug, Clone, PartialEq)]
struct Tracking {
    playback: String,
    watchtime: Option<String>,
    check_in: Option<String>,
    every: Duration,
}

/// The song being listened to.
pub struct Heard {
    ticket: u64,
    turn: u64,
    video: String,
    nonce: String,
    listened: Duration,
    at: Instant,
    counted: bool,
    /// Set by the task that registered the play.
    tracking: Arc<Mutex<Option<Tracking>>>,
    reported: Duration,
}

/// The web player's version stamp, which YouTube wants quoted: (session's turn, stamp).
static STAMP: LazyLock<Mutex<Option<(u64, u64)>>> = LazyLock::new(Mutex::default);

fn between<'a>(text: &'a str, a: &str, b: &str) -> Option<&'a str> {
    text.split_once(a)?.1.split_once(b).map(|p| p.0)
}

async fn stamp(http: &reqwest::Client, s: &Session, turn: u64) -> Option<u64> {
    let mut kept = STAMP.lock().await;
    if let Some((of, stamp)) = *kept
        && of == turn
    {
        return Some(stamp);
    }
    let get = |url: String, own: bool| {
        let mut r = http.get(url).header("User-Agent", youtube::AGENT).timeout(Duration::from_secs(20));
        for (k, v) in if own { account::headers(s) } else { vec![] } {
            r = r.header(k, v);
        }
        async move {
            let r = r.send().await.ok()?.error_for_status().ok()?;
            if own {
                account::renew(s, account::given(r.headers()).iter().map(|(k, v)| (k.as_str(), v.as_str())));
            }
            r.text().await.ok()
        }
    };
    let page = get(account::MUSIC.into(), true).await?;
    let script = between(&page, "\"jsUrl\":\"", "\"").filter(|p| p.starts_with("/s/player/"))?;
    let script = get(format!("https://music.youtube.com{script}"), false).await?;
    let found = read_stamp(&script)?;
    *kept = Some((turn, found));
    Some(found)
}

fn read_stamp(script: &str) -> Option<u64> {
    ["signatureTimestamp:", "sts:"].iter().find_map(|k| script.split(k).skip(1).find_map(|r| r.get(..5)?.parse().ok()))
}

fn tracking_in(v: &Value) -> Option<Tracking> {
    let t = &v["playbackTracking"];
    let url = |k: &str| t[k]["baseUrl"].as_str().filter(|u| !u.is_empty()).map(str::to_owned);
    Some(Tracking {
        playback: url("videostatsPlaybackUrl")?,
        watchtime: url("videostatsWatchtimeUrl"),
        check_in: url("atrUrl"),
        every: Duration::from_secs(t["videostatsDefaultFlushIntervalSeconds"].as_u64().unwrap_or(40).clamp(10, 60)),
    })
}

/// The report's address, if it's one of YouTube's own: the account's cookies go with it.
fn report(url: &str, nonce: &str, about: bool, more: &[(&str, String)]) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(url)?;
    let host = ["s.youtube.com", "www.youtube.com", "music.youtube.com", "youtube.com"]
        .contains(&u.host_str().unwrap_or_default());
    let path = ["/api/stats/playback", "/api/stats/watchtime", "/api/stats/atr"].contains(&u.path());
    if u.scheme() != "https" || !host || !path || u.port().is_some() || !u.username().is_empty() {
        bail!("not one of YouTube's addresses");
    }
    let mut set: Vec<(&str, String)> = vec![("cpn", nonce.to_owned())];
    if about {
        let own = [
            ("ver", "2"),
            ("c", "WEB_REMIX"),
            ("cver", youtube::VERSION),
            ("cplayer", "UNIPLAYER"),
            ("cbr", "Chrome"),
            ("cbrver", "141.0.0.0"),
            ("cos", "Windows"),
            ("cosver", "10.0"),
            ("hl", "en_US"),
            ("cr", "US"),
        ];
        set.extend(own.map(|(k, v)| (k, v.to_owned())));
    }
    set.extend(more.iter().cloned());
    let kept: Vec<(String, String)> =
        u.query_pairs().filter(|(k, _)| !set.iter().any(|s| s.0 == k)).map(|(k, v)| (k.into(), v.into())).collect();
    let mut out = u;
    out.query_pairs_mut().clear().extend_pairs(kept).extend_pairs(set);
    Ok(out)
}

/// Sent once: after a lost answer nobody knows if it counted, and twice would be worse than not.
async fn send(s: &Session, url: reqwest::Url) -> Result<()> {
    static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap_or_default()
    });
    let mut r = HTTP
        .get(url)
        .header("User-Agent", youtube::AGENT)
        .header("Origin", "https://music.youtube.com")
        .header("Referer", account::MUSIC)
        .timeout(Duration::from_secs(15));
    for (k, v) in account::headers(s) {
        r = r.header(k, v);
    }
    let status = r.send().await?.status();
    if !status.is_success() {
        bail!("YouTube answered {status}");
    }
    Ok(())
}

async fn register(http: reqwest::Client, s: Session, turn: u64, video: String, nonce: String) -> Result<Tracking> {
    let stamp = stamp(&http, &s, turn).await;
    let t =
        tracking_in(&youtube::player(&http, &s, &video, stamp).await?).context("YouTube gave nowhere to report it")?;
    send(&s, report(&t.playback, &nonce, true, &[])?).await?;
    if let Some(url) = &t.check_in {
        _ = send(&s, report(url, &nonce, false, &[])?).await;
    }
    Ok(t)
}

impl Core {
    /// Called with every tick: `sounding` when the song is being heard.
    pub fn listen(&mut self, sounding: bool) {
        if self.heard.as_ref().is_some_and(|h| h.ticket != self.ticket) {
            self.stop_listening();
        }
        let Some(s) = account::current().filter(|_| self.account.history && !self.offline) else {
            self.heard = None;
            return;
        };
        let Some(song) = self.current.as_ref().filter(|s| s.source == Source::YouTube) else { return };
        let now = Instant::now();
        let turn = self.account.turn;
        let ticket = self.ticket;
        let h = self.heard.get_or_insert_with(|| {
            const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
            let mut r = rand::rng();
            let nonce = (0..16).map(|_| LETTERS[r.random_range(0..LETTERS.len())] as char).collect();
            Heard {
                ticket,
                turn,
                video: song.key.clone(),
                nonce,
                listened: Duration::ZERO,
                at: now,
                counted: false,
                tracking: Arc::default(),
                reported: Duration::ZERO,
            }
        });
        // A long gap is the PC asleep, not someone listening.
        let gap = now - std::mem::replace(&mut h.at, now);
        if sounding && gap < Duration::from_secs(2) {
            h.listened += gap;
        }
        if h.turn != turn {
            return;
        }
        if !h.counted && h.listened >= LEAST {
            h.counted = true;
            let (work, slot) =
                (register(self.http.clone(), s, turn, h.video.clone(), h.nonce.clone()), h.tracking.clone());
            self.rt.spawn(async move {
                let r = work.await;
                #[cfg(debug_assertions)]
                println!(
                    "history: {}",
                    r.as_ref().map_or_else(
                        |e| format!("not registered: {e:#}"),
                        |t| format!("registered, reports every {:?}", t.every)
                    )
                );
                *slot.lock().await = r.ok();
            });
            return;
        }
        let every = h.tracking.try_lock().ok().and_then(|t| t.as_ref().map(|t| t.every));
        if every.is_some_and(|e| h.listened >= h.reported + e) {
            h.reported = h.listened;
            self.report_heard(false);
        }
    }

    fn report_heard(&self, last: bool) {
        let (Some(h), Some(s)) = (&self.heard, account::current()) else { return };
        if !h.counted || h.turn != self.account.turn {
            return;
        }
        let (slot, nonce, seconds) = (h.tracking.clone(), h.nonce.clone(), h.listened.as_secs().to_string());
        self.rt.spawn(async move {
            let Some(url) = slot.lock().await.as_ref().and_then(|t| t.watchtime.clone()) else { return };
            let mut more = vec![
                ("st", "0".to_owned()),
                ("et", seconds.clone()),
                ("cmt", seconds),
                ("state", if last { "paused" } else { "playing" }.to_owned()),
            ];
            if last {
                more.push(("final", "1".into()));
            }
            if let Ok(url) = report(&url, &nonce, true, &more) {
                _ = send(&s, url).await;
            }
        });
    }

    pub fn stop_listening(&mut self) {
        self.report_heard(true);
        self.heard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_go_to_youtube_only() {
        let u = report(
            "https://s.youtube.com/api/stats/playback?docid=x&ver=1&cpn=old",
            "NONCE",
            true,
            &[("et", "31".into())],
        )
        .unwrap();
        let q: Vec<(String, String)> = u.query_pairs().into_owned().collect();
        let of = |k: &str| q.iter().filter(|p| p.0 == k).map(|p| p.1.as_str()).collect::<Vec<_>>();
        assert_eq!((of("docid"), of("ver"), of("cpn"), of("et")), (vec!["x"], vec!["2"], vec!["NONCE"], vec!["31"]));
        for bad in [
            "http://s.youtube.com/api/stats/playback",
            "https://evil.example/api/stats/playback",
            "https://s.youtube.com/other",
            "https://a@s.youtube.com/api/stats/atr",
            "https://s.youtube.com:444/api/stats/atr",
        ] {
            assert!(report(bad, "n", true, &[]).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_the_player() {
        assert_eq!(read_stamp("a={sts:x};b={signatureTimestamp:20431,c:1}"), Some(20431));
        assert_eq!(read_stamp("nothing"), None);
        let t = tracking_in(&json!({"playbackTracking": {"videostatsPlaybackUrl": {"baseUrl": "a"}, "videostatsDefaultFlushIntervalSeconds": 5}})).unwrap();
        assert_eq!((t.playback.as_str(), t.watchtime, t.every), ("a", None, Duration::from_secs(10)));
        assert_eq!(tracking_in(&json!({})), None);
    }
}
