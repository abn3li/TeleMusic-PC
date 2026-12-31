//! Finding the addresses of sites: by Windows, or by a service picked in Settings for networks whose
//! own answers are wrong or slow. The service is asked over HTTPS at a fixed address, so the network
//! can't read or change the question. The user's own may also be a plain server, asked the old open
//! way. When it doesn't answer, Windows is asked instead.
use anyhow::Context;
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
/// The choice that asks the address the user typed.
pub const OWN: &str = "Custom";
/// A service that didn't answer is left alone this long.
const REST: Duration = Duration::from_secs(300);

static PICKED: AtomicUsize = AtomicUsize::new(0);
static ADDRESS: Mutex<Option<Own>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
enum Own {
    Server(IpAddr),
    /// Asked over HTTPS.
    Site(String),
}

fn read_own(text: &str) -> Option<Own> {
    if let Ok(ip) = text.parse::<IpAddr>() {
        return (!ip.is_unspecified() && !ip.is_multicast()).then_some(Own::Server(ip));
    }
    let url = reqwest::Url::parse(text).ok()?;
    (url.scheme() == "https" && url.host_str().is_some()).then(|| Own::Site(text.to_owned()))
}

/// Takes the user's address, or "" for none. False when it can't be one.
pub fn set_own(text: &str) -> bool {
    let own = read_own(text);
    let good = own.is_some() || text.is_empty();
    if good {
        *ADDRESS.lock().unwrap() = own;
    }
    good
}

/// The choice takes effect with the next site looked for.
pub fn pick(name: &str) {
    let at = if name == OWN { CHOICES.len() } else { CHOICES.iter().position(|c| c.0 == name).unwrap_or(0) };
    PICKED.store(at, Relaxed);
}

pub fn picked() -> &'static str {
    CHOICES.get(PICKED.load(Relaxed)).map_or(OWN, |c| c.0)
}

#[derive(Default)]
struct Kept {
    /// What was found, and until when it holds.
    known: HashMap<(String, String), (Vec<IpAddr>, Instant)>,
    resting: HashMap<String, Instant>,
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

    /// Asks the user's own server for one kind of address.
    async fn ask_own(&self, own: &Own, site: &str, kind: u16) -> anyhow::Result<(Vec<IpAddr>, u64)> {
        let id = rand::random::<u16>();
        let answer = match own {
            Own::Site(url) => {
                // Over HTTPS the number stays 0, so answers can be shared on the way.
                let r = self.http.post(url).header("Content-Type", "application/dns-message");
                let r = r.header("Accept", "application/dns-message").body(question(0, site, kind)?).send().await?;
                return read(&crate::web::read(r.error_for_status()?, 64 << 10).await?, 0, kind);
            }
            Own::Server(ip) => {
                let from = if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
                let socket = tokio::net::UdpSocket::bind(from).await?;
                socket.connect((*ip, 53)).await?;
                socket.send(&question(id, site, kind)?).await?;
                let mut out = vec![0; 4096];
                let work = async {
                    loop {
                        let n = socket.recv(&mut out).await?;
                        // Anything else isn't the answer to this question.
                        if n >= 12 && out[..2] == id.to_be_bytes() {
                            return std::io::Result::Ok(n);
                        }
                    }
                };
                let n = tokio::time::timeout(Duration::from_millis(2500), work).await??;
                out.truncate(n);
                out
            }
        };
        read(&answer, id, kind)
    }

    /// None: Windows should be asked.
    async fn find(&self, at: usize, site: &str) -> Option<Vec<IpAddr>> {
        let own = if at == CHOICES.len() { Some(ADDRESS.lock().unwrap().clone()?) } else { None };
        let service = own.as_ref().map_or_else(|| CHOICES[at].1.to_owned(), |o| format!("{o:?}"));
        let key = (service.clone(), site.to_lowercase());
        {
            let kept = self.kept.lock().unwrap();
            let now = Instant::now();
            if let Some((found, _)) = kept.known.get(&key).filter(|k| k.1 > now) {
                return Some(found.clone());
            }
            if at == 0 || kept.resting.get(&service).is_some_and(|until| *until > now) {
                return None;
            }
        }
        for (kind, number) in [("A", 1), ("AAAA", 28)] {
            let answer = match &own {
                Some(o) => self.ask_own(o, site, number).await.ok(),
                None => self.ask(CHOICES[at].1, site, kind).await.ok().map(|a| addresses(&a)),
            };
            let Some((found, seconds)) = answer else {
                self.kept.lock().unwrap().resting.insert(service, Instant::now() + REST);
                return None;
            };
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

/// A question as DNS servers read it (RFC 1035).
fn question(id: u16, site: &str, kind: u16) -> anyhow::Result<Vec<u8>> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for part in site.trim_end_matches('.').split('.') {
        anyhow::ensure!((1..=63).contains(&part.len()) && part.is_ascii(), "not a site's name");
        out.push(part.len() as u8);
        out.extend(part.as_bytes());
    }
    out.push(0);
    out.extend(kind.to_be_bytes());
    out.extend([0, 1]);
    Ok(out)
}

/// The addresses in a server's answer, and for how many seconds they hold.
fn read(b: &[u8], id: u16, kind: u16) -> anyhow::Result<(Vec<IpAddr>, u64)> {
    fn two(b: &[u8], at: usize) -> anyhow::Result<usize> {
        Ok(usize::from(*b.get(at).context("cut short")?) << 8 | usize::from(*b.get(at + 1).context("cut short")?))
    }
    /// Past a name: its parts, or a pointer to ones that came before.
    fn past(b: &[u8], mut at: usize) -> anyhow::Result<usize> {
        loop {
            match *b.get(at).context("cut short")? {
                0 => return Ok(at + 1),
                n if n >= 0xC0 => return Ok(at + 2),
                n => at += usize::from(n) + 1,
            }
        }
    }
    anyhow::ensure!(two(b, 0)? == usize::from(id) && two(b, 2)? & 0x8000 != 0, "not this question's answer");
    let refused = two(b, 2)? & 0xF;
    anyhow::ensure!(refused == 0 || refused == 3, "the server refused");
    let mut at = 12;
    for _ in 0..two(b, 4)? {
        at = past(b, at)? + 4;
    }
    let (mut found, mut seconds) = (vec![], 3600);
    for _ in 0..two(b, 6)? {
        at = past(b, at)?;
        let (this, long, size) = (two(b, at)?, two(b, at + 4)? << 16 | two(b, at + 6)?, two(b, at + 8)?);
        let data = b.get(at + 10..at + 10 + size).context("cut short")?;
        let ip = <[u8; 4]>::try_from(data).map(IpAddr::from).or_else(|_| <[u8; 16]>::try_from(data).map(IpAddr::from));
        // Networks that block a site often answer with no real address.
        if let Ok(ip) = ip.as_ref()
            && this == usize::from(kind)
            && !ip.is_unspecified()
        {
            found.push(*ip);
            seconds = seconds.min(long as u64);
        }
        at += 10 + size;
    }
    Ok((found, seconds))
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

    #[test]
    fn speaks_to_plain_servers() {
        let q = question(7, "a.example", 1).unwrap();
        assert_eq!(q, b"\x00\x07\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x07example\x00\x00\x01\x00\x01");
        let mut a = q.clone();
        (a[2], a[3], a[7]) = (0x81, 0x80, 2);
        // Another name for it first, then the address.
        a.extend(b"\xC0\x0C\x00\x05\x00\x01\x00\x00\x00\x05\x00\x02\xC0\x0E");
        a.extend(b"\xC0\x0C\x00\x01\x00\x01\x00\x00\x00\x5A\x00\x04\x01\x02\x03\x04");
        assert_eq!(read(&a, 7, 1).unwrap(), (vec!["1.2.3.4".parse().unwrap()], 90));
        assert!(read(&a, 8, 1).is_err() && read(&q, 7, 1).is_err());
        for n in 0..a.len() {
            assert!(read(&a[..n], 7, 1).is_err(), "{n}");
        }
        assert!(question(1, "a..b", 1).is_err());
        assert_eq!(read_own("9.9.9.9"), Some(Own::Server("9.9.9.9".parse().unwrap())));
        assert_eq!(
            read_own("https://dns.quad9.net/dns-query"),
            Some(Own::Site("https://dns.quad9.net/dns-query".into()))
        );
        for bad in ["", "dns", "http://1.1.1.1/dns-query", "0.0.0.0"] {
            assert_eq!(read_own(bad), None, "{bad}");
        }
    }

    // Asks a plain server and an encrypted one: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_own_servers_answer() {
        let names = Names::new().unwrap();
        for own in ["9.9.9.9", "https://dns.quad9.net/dns-query"] {
            let found = names.ask_own(&read_own(own).unwrap(), "music.youtube.com", 1).await;
            println!("{own}: {found:?}");
            assert!(found.is_ok_and(|f| !f.0.is_empty()));
        }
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
