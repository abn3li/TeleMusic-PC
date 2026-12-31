//! MTProto proxies, the ones shared as tg://proxy links. The Telegram library only knows SOCKS5, so
//! this answers it as one on this PC, and speaks the proxy's own language to the outside.
use anyhow::{Context, Result, anyhow, bail};
use base64::prelude::*;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::{
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    task::{JoinHandle, JoinSet},
    time::timeout,
};

type Cipher = ctr::Ctr128BE<aes::Aes256>;
const PLAIN: [u8; 4] = [0xee; 4];
const PADDED: [u8; 4] = [0xdd; 4];
const MOST: usize = 16 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Proxy {
    host: String,
    port: u16,
    secret: String,
    key: [u8; 16],
    /// Packets get a random length.
    padded: bool,
    /// The site its traffic is dressed up as.
    site: Option<String>,
}

impl Proxy {
    /// Reads tg://proxy?server=...&port=...&secret=... or the same at t.me.
    pub fn read(link: &str) -> Result<Proxy> {
        let (_, query) = link.trim().split_once("proxy?").context("That isn't a proxy link.")?;
        let find = |k: &str| {
            let url = reqwest::Url::parse(&format!("tg://proxy?{query}")).ok()?;
            url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty())
        };
        let (Some(host), Some(port), Some(secret)) =
            (find("server"), find("port").and_then(|p| p.parse().ok()), find("secret"))
        else {
            bail!("The proxy link is missing its server, port or secret.")
        };
        // A plus sign in a link reads as a space.
        let secret = secret.replace(' ', "+");
        let bytes = bytes_of(&secret).context("The proxy link's secret isn't right.")?;
        let (key, padded, site) = match (bytes.len(), bytes.first()) {
            (16, _) => (&bytes[..], false, None),
            (17, Some(0xdd)) => (&bytes[1..], true, None),
            (18.., Some(0xee)) => (
                &bytes[1..17],
                true,
                Some(
                    String::from_utf8(bytes[17..].to_vec())
                        .ok()
                        .filter(|s| s.is_ascii() && s.len() < 183)
                        .context("The proxy link's secret isn't right.")?,
                ),
            ),
            _ => bail!("The proxy link's secret isn't right."),
        };
        Ok(Proxy { host, port, key: key.try_into()?, secret, padded, site })
    }

    pub fn link(&self) -> String {
        let secret = self.secret.replace('+', "%2B");
        format!("tg://proxy?server={}&port={}&secret={secret}", self.host, self.port)
    }
}

fn bytes_of(secret: &str) -> Option<Vec<u8>> {
    if secret.len().is_multiple_of(2) && secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (0..secret.len()).step_by(2).map(|i| u8::from_str_radix(&secret[i..i + 2], 16).ok()).collect();
    }
    let plain = secret.trim_end_matches('=').replace('+', "-").replace('/', "_");
    BASE64_URL_SAFE_NO_PAD.decode(plain).ok()
}

/// The proxy, as a SOCKS5 one on this PC. Dropped, everything through it ends.
pub struct Bridge {
    task: JoinHandle<()>,
    pub url: String,
    pub trouble: Arc<Mutex<Option<String>>>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Bridge {
    /// Must be called inside the tokio runtime. `dc` tells which of Telegram's data centres is at an address.
    pub fn open(proxy: Proxy, dc: impl Fn(Ipv4Addr) -> Option<i32> + Send + Sync + 'static) -> Result<Bridge> {
        let here = std::net::TcpListener::bind("127.0.0.1:0")?;
        here.set_nonblocking(true)?;
        let url = format!("socks5://{}", here.local_addr()?);
        let here = TcpListener::from_std(here)?;
        let trouble = Arc::new(Mutex::new(None));
        let (proxy, dc, note) = (Arc::new(proxy), Arc::new(dc), trouble.clone());
        let task = tokio::spawn(async move {
            // Held here, so they end with it.
            let mut open = JoinSet::new();
            loop {
                tokio::select! {
                    c = here.accept() => match c {
                        Ok((c, _)) => {
                            let (proxy, dc, note) = (proxy.clone(), dc.clone(), note.clone());
                            open.spawn(async move {
                                let r = carry(c, &proxy, &*dc, &note).await;
                                if let Err(e) = r {
                                    *note.lock().unwrap() = Some(format!("{e:#}"));
                                }
                            });
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                    },
                    Some(_) = open.join_next() => {}
                }
            }
        });
        Ok(Bridge { task, url, trouble })
    }
}

/// One connection, from the library to the proxy and back.
async fn carry(
    mut c: TcpStream,
    proxy: &Proxy,
    dc: &(dyn Fn(Ipv4Addr) -> Option<i32> + Send + Sync),
    note: &Mutex<Option<String>>,
) -> Result<()> {
    let mut hello = [0; 2];
    c.read_exact(&mut hello).await?;
    c.read_exact(&mut vec![0; hello[1] as usize]).await?;
    c.write_all(&[5, 0]).await?;
    let mut ask = [0; 10];
    c.read_exact(&mut ask).await?;
    let to = Ipv4Addr::new(ask[4], ask[5], ask[6], ask[7]);
    // Only Telegram's own addresses go through.
    let Some(dc) = (if ask[..4] == [5, 1, 0, 1] { dc(to) } else { None }) else {
        c.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Ok(());
    };
    let link = match timeout(Duration::from_secs(15), dial(proxy, dc))
        .await
        .unwrap_or_else(|_| Err(anyhow!("The proxy doesn't answer.")))
    {
        Ok(l) => l,
        Err(e) => {
            _ = c.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return Err(e);
        }
    };
    c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    let (mut reader, mut writer) = link;
    let (mut from, mut to) = c.into_split();
    let up = async {
        let mut tag = [0; 4];
        from.read_exact(&mut tag).await?;
        while let Ok(len) = from.read_u32_le().await {
            let len = len as usize;
            if len > MOST {
                bail!("too long");
            }
            let extra = if proxy.padded { rand::random_range(0..16) } else { 0 };
            let mut out = Vec::with_capacity(4 + len + extra);
            out.extend(((len + extra) as u32).to_le_bytes());
            out.resize(4 + len, 0);
            from.read_exact(&mut out[4..]).await?;
            out.extend((0..extra).map(|_| rand::random::<u8>()));
            writer.send(out).await?;
        }
        anyhow::Ok(())
    };
    let down = async {
        let mut first = true;
        loop {
            let mut len = [0; 4];
            if let Err(e) = reader.read(&mut len).await {
                // A proxy that doesn't like the secret just hangs up.
                return if first {
                    Err(e.context("The proxy hung up. Its secret may be wrong or changed."))
                } else {
                    Ok(())
                };
            }
            let len = u32::from_le_bytes(len) as usize;
            if len > MOST {
                bail!("The proxy answered with something unexpected.");
            }
            let mut packet = vec![0; len];
            reader.read(&mut packet).await?;
            if proxy.padded {
                packet.truncate(real_length(&packet));
            }
            if std::mem::take(&mut first) {
                *note.lock().unwrap() = None;
            }
            to.write_all(&(packet.len() as u32).to_le_bytes()).await?;
            to.write_all(&packet).await?;
        }
    };
    tokio::select! { r = up => r, r = down => r }
}

/// A packet's length without its random end.
fn real_length(p: &[u8]) -> usize {
    match p.len() {
        // Only an error's number.
        0..24 => p.len().min(4),
        // Not encrypted yet: it says its own length.
        n if p[..8] == [0; 8] => n.min(20 + u32::from_le_bytes(p[16..20].try_into().unwrap()) as usize),
        n => 24 + (n - 24) / 16 * 16,
    }
}

struct Reader {
    from: OwnedReadHalf,
    cipher: Cipher,
    tls: bool,
    /// What's left of the TLS record being read.
    left: usize,
}

struct Writer {
    to: OwnedWriteHalf,
    cipher: Cipher,
    tls: bool,
}

impl Reader {
    async fn read(&mut self, out: &mut [u8]) -> Result<()> {
        let mut at = 0;
        while at < out.len() {
            if self.tls && self.left == 0 {
                let mut head = [0; 5];
                self.from.read_exact(&mut head).await?;
                let len = u16::from_be_bytes([head[3], head[4]]) as usize;
                match head[0] {
                    0x17 => self.left = len,
                    0x14 => _ = self.from.read_exact(&mut vec![0; len]).await?,
                    _ => bail!("The proxy closed the connection."),
                }
                continue;
            }
            let end = if self.tls { out.len().min(at + self.left) } else { out.len() };
            let n = self.from.read(&mut out[at..end]).await?;
            if n == 0 {
                bail!("The proxy closed the connection.");
            }
            at += n;
            self.left = self.left.saturating_sub(n);
        }
        self.cipher.apply_keystream(out);
        Ok(())
    }
}

impl Writer {
    async fn send(&mut self, mut data: Vec<u8>) -> Result<()> {
        self.cipher.apply_keystream(&mut data);
        self.raw(&data).await
    }

    async fn raw(&mut self, data: &[u8]) -> Result<()> {
        if !self.tls {
            return Ok(self.to.write_all(data).await?);
        }
        let mut out = Vec::with_capacity(data.len() + 64);
        for part in data.chunks(8192) {
            out.extend([0x17, 3, 3]);
            out.extend((part.len() as u16).to_be_bytes());
            out.extend(part);
        }
        Ok(self.to.write_all(&out).await?)
    }
}

async fn dial(proxy: &Proxy, dc: i32) -> Result<(Reader, Writer)> {
    let mut c = TcpStream::connect((proxy.host.as_str(), proxy.port)).await.context("Couldn't reach the proxy.")?;
    c.set_nodelay(true)?;
    if let Some(site) = &proxy.site {
        dress(&mut c, &proxy.key, site).await?;
    }
    let (init, up, down) = opening(&proxy.key, if proxy.padded { PADDED } else { PLAIN }, dc);
    let tls = proxy.site.is_some();
    let (from, to) = c.into_split();
    let mut writer = Writer { to, cipher: up, tls };
    if tls {
        writer.to.write_all(&[0x14, 3, 3, 0, 1, 1]).await?;
    }
    writer.raw(&init).await?;
    Ok((Reader { from, cipher: down, tls, left: 0 }, writer))
}

fn cipher(part: &[u8], key: &[u8; 16]) -> Cipher {
    let full: [u8; 32] = Sha256::new().chain_update(&part[..32]).chain_update(key).finalize().into();
    let iv: [u8; 16] = part[32..48].try_into().unwrap();
    Cipher::new(&full.into(), &iv.into())
}

/// The 64 bytes that open a connection, and what locks each way after them.
fn opening(key: &[u8; 16], tag: [u8; 4], dc: i32) -> ([u8; 64], Cipher, Cipher) {
    let mut init: [u8; 64] = loop {
        let b: [u8; 64] = std::array::from_fn(|_| rand::random());
        // These would read as another kind of connection.
        let taken: [&[u8]; 7] = [b"HEAD", b"POST", b"GET ", b"OPTI", &PLAIN, &PADDED, &[0x16, 3, 1, 2]];
        if b[0] != 0xef && !taken.contains(&&b[..4]) && b[4..8] != [0; 4] {
            break b;
        }
    };
    init[56..60].copy_from_slice(&tag);
    init[60..62].copy_from_slice(&(dc as i16).to_le_bytes());
    let mut back = init;
    back[8..56].reverse();
    let (mut up, down) = (cipher(&init[8..56], key), cipher(&back[8..56], key));
    let mut locked = init;
    up.apply_keystream(&mut locked);
    init[56..].copy_from_slice(&locked[56..]);
    (init, up, down)
}

fn sign(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).unwrap();
    parts.iter().for_each(|p| m.update(p));
    m.finalize().into_bytes().into()
}

/// Opens the connection the way a browser opens a site. The secret signs the hello, and the answer.
async fn dress(c: &mut TcpStream, key: &[u8; 16], site: &str) -> Result<()> {
    let mut hello = hello(site);
    let mut random = sign(key, &[&hello]);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as u32;
    for (r, t) in random[28..].iter_mut().zip(now.to_le_bytes()) {
        *r ^= t;
    }
    hello[11..43].copy_from_slice(&random);
    c.write_all(&hello).await?;
    // Its hello, a change of cipher, and the first locked part.
    let mut answer = vec![];
    for kind in [0x16, 0x14, 0x17] {
        let mut head = [0; 5];
        c.read_exact(&mut head).await.context("The proxy hung up. Its secret may be wrong, or this PC's clock.")?;
        let at = answer.len() + 5;
        answer.extend(head);
        answer.resize(at + u16::from_be_bytes([head[3], head[4]]) as usize, 0);
        c.read_exact(&mut answer[at..]).await?;
        if head[0] != kind {
            bail!("The proxy answered like an ordinary site. Its secret may be wrong, or this PC's clock.");
        }
    }
    if answer.len() < 43 {
        bail!("The proxy answered with something unexpected.");
    }
    let given: [u8; 32] = answer[11..43].try_into()?;
    answer[11..43].fill(0);
    if sign(key, &[&random, &answer]) != given {
        bail!("The proxy answered like an ordinary site. Its secret may be wrong, or this PC's clock.");
    }
    Ok(())
}

/// A browser's hello to a site, 517 bytes, with room for the signature left empty.
fn hello(site: &str) -> Vec<u8> {
    // Browsers put made-up values here and there, so servers get used to not knowing some.
    let odd = |not: u8| loop {
        let b = rand::random::<u8>() & 0xf0 | 0x0a;
        if b != not {
            break b;
        }
    };
    let (g1, g2) = (odd(0), odd(0));
    let g3 = odd(g1);
    let random = |n: usize| (0..n).map(|_| rand::random::<u8>()).collect::<Vec<u8>>();
    let ext = |kind: u16, body: &[u8]| [&kind.to_be_bytes()[..], &(body.len() as u16).to_be_bytes(), body].concat();
    let name = site.as_bytes();
    let n = name.len() as u16;
    let mut share = random(32);
    share[31] &= 0x7f;
    let mut all = [
        ext(u16::from_be_bytes([g1, g1]), &[]),
        ext(0, &[&(n + 3).to_be_bytes()[..], &[0], &n.to_be_bytes(), name].concat()),
        ext(0x17, &[]),
        ext(0xff01, &[0]),
        ext(0x0a, &[0, 8, g2, g2, 0, 0x1d, 0, 0x17, 0, 0x18]),
        ext(0x0b, &[1, 0]),
        ext(0x23, &[]),
        ext(0x10, b"\x00\x0c\x02h2\x08http/1.1"),
        ext(5, &[1, 0, 0, 0, 0]),
        ext(0x0d, &[0, 0x10, 4, 3, 8, 4, 4, 1, 5, 3, 8, 5, 5, 1, 8, 6, 6, 1]),
        ext(0x12, &[]),
        ext(0x33, &[&[0, 0x29, g2, g2, 0, 1, 0, 0, 0x1d, 0, 0x20][..], &share].concat()),
        ext(0x2d, &[1, 1]),
        ext(0x2b, &[6, g1, g1, 3, 4, 3, 3]),
        ext(0x1b, &[2, 0, 2]),
        ext(u16::from_be_bytes([g3, g3]), &[0]),
    ]
    .concat();
    let ciphers = [
        &[g1, g1][..],
        &[
            0x13, 1, 0x13, 2, 0x13, 3, 0xc0, 0x2b, 0xc0, 0x2f, 0xc0, 0x2c, 0xc0, 0x30, 0xcc, 0xa9, 0xcc, 0xa8, 0xc0,
            0x13, 0xc0, 0x14, 0, 0x9c, 0, 0x9d, 0, 0x2f, 0, 0x35,
        ],
    ]
    .concat();
    let start =
        [&[3, 3][..], &[0; 32], &[32], &random(32), &(ciphers.len() as u16).to_be_bytes(), &ciphers, &[1, 0]].concat();
    let sofar = 9 + start.len() + 2 + all.len();
    all.extend(ext(0x15, &vec![0; 513usize.saturating_sub(sofar)]));
    let body = [&start[..], &(all.len() as u16).to_be_bytes(), &all].concat();
    let long = (body.len() as u32).to_be_bytes();
    [&[0x16, 3, 1][..], &(body.len() as u16 + 4).to_be_bytes(), &[1], &long[1..], &body].concat()
}

/// Whether a saved proxy is one of these.
pub fn is_link(saved: &str) -> bool {
    saved.starts_with("tg://proxy?")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn reads_links() {
        let p = Proxy::read(&format!("tg://proxy?server=a.b&port=443&secret={KEY}")).unwrap();
        assert_eq!((p.host.as_str(), p.port, p.key[1], p.padded, p.site.clone()), ("a.b", 443, 0x11, false, None));
        assert!(Proxy::read(&format!("https://t.me/proxy?server=a&port=1&secret=dd{KEY}")).unwrap().padded);
        let bytes = [&[0xee][..], &p.key, b"example.com"].concat();
        for secret in [
            format!("ee{KEY}6578616d706c652e636f6d"),
            BASE64_URL_SAFE_NO_PAD.encode(&bytes),
            BASE64_STANDARD.encode(&bytes),
        ] {
            let p = Proxy::read(&format!("tg://proxy?server=a&port=1&secret={secret}")).unwrap();
            assert_eq!((p.site.as_deref(), p.key[15]), (Some("example.com"), 0xff));
            assert_eq!(Proxy::read(&p.link()).unwrap(), p);
        }
        for bad in [
            "tg://proxy?server=a&port=1",
            "tg://proxy?server=a&port=x&secret=00",
            "tg://proxy?server=a&port=1&secret=0011",
        ] {
            assert!(Proxy::read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn takes_the_random_end_off() {
        let mut p = vec![0; 20 + 40 + 7];
        p[16] = 40;
        assert_eq!(real_length(&p), 60);
        assert_eq!(real_length(&[9; 24 + 32 + 15]), 56);
        assert_eq!(real_length(&[9; 11]), 4);
        for site in ["a.io", "a-rather-long-name.example.com"] {
            let h = hello(site);
            assert_eq!((h.len(), u16::from_be_bytes([h[3], h[4]])), (517, 512));
        }
    }

    /// A proxy's side of it: takes the connection, checks everything, and refuses like Telegram would.
    async fn proxy(on: TcpListener, key: [u8; 16], tls: bool, tag: [u8; 4]) -> (i16, Vec<u8>) {
        let (mut c, _) = on.accept().await.unwrap();
        if tls {
            let mut hello = vec![0; 517];
            c.read_exact(&mut hello).await.unwrap();
            let random: [u8; 32] = hello[11..43].try_into().unwrap();
            hello[11..43].fill(0);
            let want = sign(&key, &[&hello]);
            assert_eq!(want[..28], random[..28]);
            let at = u32::from_le_bytes(std::array::from_fn(|i| want[28 + i] ^ random[28 + i]));
            assert!((SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32).abs_diff(at) < 5);
            let mut answer =
                [&[0x16, 3, 3, 0, 122][..], &[2; 122], &[0x14, 3, 3, 0, 1, 1, 0x17, 3, 3, 1, 0], &[7; 256]].concat();
            answer[11..43].fill(0);
            let signed = sign(&key, &[&random, &answer]);
            answer[11..43].copy_from_slice(&signed);
            c.write_all(&answer).await.unwrap();
        }
        let (from, to) = c.into_split();
        // Read as it comes, then unlocked by hand.
        let none = || cipher(&[0; 48], &[0; 16]);
        let mut r = Reader { from, cipher: none(), tls, left: 0 };
        let mut undo = none();
        let mut raw = async |n: usize, r: &mut Reader| {
            let mut b = vec![0; n];
            r.read(&mut b).await.unwrap();
            undo.apply_keystream(&mut b);
            b
        };
        let mut init = raw(64, &mut r).await;
        let mut theirs = cipher(&init[8..56], &key);
        let mut back = init.clone();
        back[8..56].reverse();
        let ours = cipher(&back[8..56], &key);
        theirs.apply_keystream(&mut init);
        assert_eq!(init[56..60], tag);
        let mut len = raw(4, &mut r).await;
        theirs.apply_keystream(&mut len);
        let mut packet = raw(u32::from_le_bytes(len.try_into().unwrap()) as usize, &mut r).await;
        theirs.apply_keystream(&mut packet);
        let mut w = Writer { to, cipher: ours, tls };
        let extra = if tag == PADDED { 9 } else { 0 };
        w.send([&(4 + extra as u32).to_le_bytes()[..], &(-404i32).to_le_bytes(), &vec![5; extra]].concat())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        (i16::from_le_bytes([init[60], init[61]]), packet)
    }

    #[tokio::test]
    async fn telegram_goes_through() {
        for (secret, tls, tag) in [
            (KEY.to_owned(), false, PLAIN),
            (format!("dd{KEY}"), false, PADDED),
            (format!("ee{KEY}6578616d706c652e636f6d"), true, PADDED),
        ] {
            let on = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let link = format!("tg://proxy?server=127.0.0.1&port={}&secret={secret}", on.local_addr().unwrap().port());
            let key = Proxy::read(&link).unwrap().key;
            let seen = tokio::spawn(proxy(on, key, tls, tag));
            let file =
                std::env::temp_dir().join(format!("telemusic-mtproxy-{}-{}.json", std::process::id(), secret.len()));
            let tg = crate::telegram::Telegram::connect(file, 1, "none".into(), Some(link)).unwrap();
            let answer = timeout(Duration::from_secs(10), tg.signed_in()).await.expect("no answer");
            let (dc, packet) = seen.await.unwrap();
            // The first packet asks for a key, unencrypted, at the data centre new accounts start from.
            assert_eq!((dc, &packet[..8]), (2, &[0; 8][..]));
            let real = real_length(&packet);
            assert!(real >= 40 && packet.len() - real < 16, "{real} of {}", packet.len());
            assert!(format!("{:?}", answer.unwrap_err()).contains("404"), "the refusal came back");
        }
    }

    #[tokio::test]
    async fn says_what_is_wrong() {
        let file = std::env::temp_dir().join(format!("telemusic-mtproxy-none-{}.json", std::process::id()));
        let on = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!(
            "tg://proxy?server=127.0.0.1&port={}&secret=ee{KEY}6578616d706c652e636f6d",
            on.local_addr().unwrap().port()
        );
        // An ordinary site: it doesn't know the secret.
        let site = tokio::spawn(async move {
            // It's tried more than once.
            while let Ok((mut c, _)) = on.accept().await {
                c.read_exact(&mut [0; 517]).await.unwrap();
                c.write_all(&[0x15, 3, 3, 0, 2, 2, 40]).await.unwrap();
            }
        });
        let tg = crate::telegram::Telegram::connect(file, 1, "none".into(), Some(link)).unwrap();
        assert!(timeout(Duration::from_secs(10), tg.signed_in()).await.expect("no answer").is_err());
        assert!(tg.proxy_trouble().unwrap().contains("ordinary site"));
        site.abort();
    }
}
