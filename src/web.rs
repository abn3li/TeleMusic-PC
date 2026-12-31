//! Rules for everything fetched from the internet: a secure link never leads to an open one, a site
//! can't send this PC to a device at home, and no answer may be bigger than what it's for.
use crate::addons::home_address;
use anyhow::{Result, bail};
use reqwest::{Url, redirect::Policy};
use std::time::Duration;

/// Why a link isn't followed, if it isn't.
fn refused(from: &Url, to: &Url) -> Option<&'static str> {
    let home = |u: &Url| home_address(u.host_str().unwrap_or_default());
    if from.scheme() == "https" && to.scheme() != "https" {
        Some("a secure link led to an open one")
    } else if home(to) && !home(from) {
        Some("a site led to an address at home")
    } else {
        None
    }
}

/// Where a site's redirects may lead.
pub fn careful() -> Policy {
    Policy::custom(|a| {
        let from = a.previous().last().cloned();
        match from.and_then(|f| refused(&f, a.url())) {
            Some(why) => a.error(why),
            None if a.previous().len() > 8 => a.error("the link goes round in circles"),
            None => a.follow(),
        }
    })
}

/// A link that came from somewhere else, such as a backup or a public list, and may be fetched.
/// A debug build also takes ones on this PC, where its stand-ins are.
pub fn outside(url: &str) -> Result<Url> {
    let u = Url::parse(url)?;
    let home = home_address(u.host_str().unwrap_or_default());
    if !matches!(u.scheme(), "http" | "https") || home && !cfg!(debug_assertions) {
        bail!("not a safe link");
    }
    Ok(u)
}

/// The whole answer, or an error once it's longer than `most`.
pub async fn read(mut answer: reqwest::Response, most: usize) -> Result<Vec<u8>> {
    let mut all = vec![];
    while let Some(part) = answer.chunk().await? {
        all.extend_from_slice(&part);
        if all.len() > most {
            bail!("the answer is too big");
        }
    }
    Ok(all)
}

pub async fn get(http: &reqwest::Client, url: Url, most: usize, time: Duration) -> Result<Vec<u8>> {
    read(http.get(url).timeout(time).send().await?.error_for_status()?, most).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn redirects_stay_safe() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(refused(&u("https://a.com/"), &u("https://b.com/")).is_none());
        assert!(refused(&u("http://a.com/"), &u("https://a.com/")).is_none());
        assert!(refused(&u("https://a.com/"), &u("http://a.com/")).is_some());
        for home in ["http://192.168.1.1/", "http://127.0.0.1:80/", "http://[::1]/", "http://router/"] {
            assert!(refused(&u("http://a.com/"), &u(home)).is_some(), "{home}");
        }
        assert!(outside("file:///C:/x").is_err() && outside(r"\\server\share\x").is_err());
    }

    #[tokio::test]
    async fn long_answers_are_cut_off() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                _ = s.read(&mut [0; 1024]).await;
                _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").await;
                _ = s.write_all(&[7; 5000]).await;
            }
        });
        let http = reqwest::Client::new();
        let time = Duration::from_secs(5);
        assert_eq!(get(&http, url.clone(), 5000, time).await.unwrap().len(), 5000);
        assert!(get(&http, url, 4999, time).await.is_err());
    }
}
