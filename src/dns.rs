//! Finding the addresses of sites: by Windows, or by a service picked in Settings for networks whose
//! own answers are wrong or slow. The service is asked over HTTPS at a fixed address, so the network
//! can't read or change the question. When it doesn't answer, Windows is asked instead.
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// The name shown, and where it's asked.
pub const CHOICES: [(&str, &str); 4] = [
    ("Windows", ""),
    ("Cloudflare", "https://1.1.1.1/dns-query"),
    ("Google", "https://8.8.8.8/resolve"),
    ("AdGuard", "https://94.140.14.14/resolve"),
];
/// A service that didn't answer is left alone this long.
const REST: Duration = Duration::from_secs(300);

static PICKED: AtomicUsize = AtomicUsize::new(0);

/// The choice takes effect with the next site looked for.
pub fn pick(name: &str) {
    PICKED.store(CHOICES.iter().position(|c| c.0 == name).unwrap_or(0), Relaxed);
}

pub fn picked() -> &'static str {
    CHOICES[PICKED.load(Relaxed)].0
}

#[derive(Default)]
struct Kept {
    /// What was found, and until when it holds.
    known: HashMap<(usize, String), (Vec<IpAddr>, Instant)>,
    resting: HashMap<usize, Instant>,
}

#[derive(Clone)]
pub struct Names {
    http: reqwest::Client,
    kept: Arc<Mutex<Kept>>,
}

impl Names {
    pub fn new() -> reqwest::Result<Self> {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(4)).build()?;
        Ok(Self { http, kept: Default::default() })
    }

    async fn ask(&self, service: &str, site: &str, kind: &str) -> reqwest::Result<Value> {
        let r = self.http.get(service).query(&[("name", site), ("type", kind)]);
        r.header("Accept", "application/dns-json").send().await?.error_for_status()?.json().await
    }

    /// None: Windows should be asked.
    async fn find(&self, at: usize, site: &str) -> Option<Vec<IpAddr>> {
        let key = (at, site.to_lowercase());
        {
            let kept = self.kept.lock().unwrap();
            let now = Instant::now();
            if let Some((found, _)) = kept.known.get(&key).filter(|k| k.1 > now) {
                return Some(found.clone());
            }
            if at == 0 || kept.resting.get(&at).is_some_and(|until| *until > now) {
                return None;
            }
        }
        for kind in ["A", "AAAA"] {
            let Ok(answer) = self.ask(CHOICES[at].1, site, kind).await else {
                self.kept.lock().unwrap().resting.insert(at, Instant::now() + REST);
                return None;
            };
            let (found, seconds) = addresses(&answer);
            if !found.is_empty() {
                let until = Instant::now() + Duration::from_secs(seconds.clamp(30, 3600));
                self.kept.lock().unwrap().known.insert(key, (found.clone(), until));
                return Some(found);
            }
        }
        None
    }
}

/// The addresses in an answer, and for how many seconds they hold.
fn addresses(answer: &Value) -> (Vec<IpAddr>, u64) {
    let mut seconds = 3600;
    let mut found = vec![];
    for a in answer["Answer"].as_array().into_iter().flatten() {
        // Other kinds of answers, such as another name for the site, aren't addresses.
        let Some(ip) = a["data"].as_str().and_then(|d| d.parse::<IpAddr>().ok()) else { continue };
        if !ip.is_unspecified() {
            seconds = seconds.min(a["TTL"].as_u64().unwrap_or(60));
            found.push(ip);
        }
    }
    (found, seconds)
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let me = self.clone();
        Box::pin(async move {
            let site = name.as_str().to_owned();
            if let Some(found) = me.find(PICKED.load(Relaxed), &site).await {
                return Ok(Box::new(found.into_iter().map(|ip| SocketAddr::new(ip, 0))) as Addrs);
            }
            let found: Vec<SocketAddr> = tokio::net::lookup_host((site.as_str(), 0)).await?.collect();
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_answers() {
        let a = json!({"Answer": [{"data": "other.name.", "TTL": 5, "type": 5}, {"data": "1.2.3.4", "TTL": 90}, {"data": "0.0.0.0", "TTL": 1}, {"data": "2a00::1", "TTL": 70}]});
        assert_eq!(addresses(&a), (vec!["1.2.3.4".parse().unwrap(), "2a00::1".parse().unwrap()], 70));
        assert!(addresses(&json!({"Status": 3})).0.is_empty());
    }

    // Asks each service for a site: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_services_answer() {
        let names = Names::new().unwrap();
        for (at, choice) in CHOICES.iter().enumerate().skip(1) {
            let found = names.find(at, "music.youtube.com").await;
            println!("{}: {found:?}", choice.0);
            assert!(found.is_some_and(|f| !f.is_empty()));
        }
    }
}
