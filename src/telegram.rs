//! Telegram: signing in, listing chats, finding their songs, and reading song files.
use crate::{
    db::NewSong,
    mtproxy::{self, Bridge, Proxy},
    session::FileSession,
};
use anyhow::{Context, Result, anyhow, bail};
use grammers_client::{
    Client, SignInError,
    client::{LoginToken, PasswordToken},
    media::{Document, Media},
    message::InputMessage,
    peer::Peer,
};
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::{Session, types::PeerId};
use grammers_tl_types as tl;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

pub const CHUNK: usize = 512 * 1024;
const AUDIO: [&str; 9] = ["mp3", "flac", "m4a", "ogg", "wav", "aac", "alac", "aiff", "mka"];

pub struct Telegram {
    client: Client,
    session: Arc<FileSession>,
    api_id: i32,
    api_hash: String,
    login: Mutex<Login>,
    runner: tokio::task::JoinHandle<()>,
    bridge: Option<Bridge>,
}

/// What backups are called and marked with, the same as the phone app's.
const MARK: &str = "#TeleMusicBackup";
const KEPT: usize = 3;

#[derive(Clone, Debug)]
pub struct Backup {
    pub key: String,
    pub name: String,
}

#[derive(Default)]
struct Login {
    code: Option<LoginToken>,
    password: Option<PasswordToken>,
}

pub enum Step {
    Ready,
    Password(String),
}

pub enum Qr {
    /// A link for the phone to scan. It changes about twice a minute.
    Show(String),
    Done(Step),
}

#[derive(Clone, Debug)]
pub struct Chat {
    pub id: i64,
    pub title: String,
    pub kind: &'static str,
}

impl Drop for Telegram {
    fn drop(&mut self) {
        self.runner.abort();
    }
}

impl Telegram {
    /// Must be called inside the tokio runtime.
    pub fn connect(session: PathBuf, api_id: i32, api_hash: String, proxy: Option<String>) -> Result<Self> {
        let session = Arc::new(FileSession::open(session));
        let mut params = ConnectionParams { app_version: env!("CARGO_PKG_VERSION").into(), ..Default::default() };
        let bridge = match proxy {
            Some(link) if mtproxy::is_link(&link) => {
                let known = session.clone();
                let dc = move |ip| {
                    (1..=5).find(|id| known.dc_option(*id).ok().flatten().is_some_and(|d| *d.ipv4.ip() == ip))
                };
                // A shape of packets the proxies take too.
                params.transport = Box::new(|| Box::new(grammers_mtproto::transport::Intermediate::new()));
                Some(Bridge::open(Proxy::read(&link)?, dc)?)
            }
            other => {
                params.proxy_url = other;
                None
            }
        };
        if let Some(b) = &bridge {
            params.proxy_url = Some(b.url.clone());
        }
        let SenderPool { runner, handle, .. } = SenderPool::with_configuration(Arc::clone(&session), api_id, params);
        let client = Client::new(handle);
        let runner = tokio::spawn(async move {
            let _ = runner.run().await;
        });
        Ok(Self { client, session, api_id, api_hash, login: Mutex::default(), runner, bridge })
    }

    /// What's wrong with the MTProto proxy, if one is used and it's in the way.
    pub fn proxy_trouble(&self) -> Option<String> {
        self.bridge.as_ref()?.trouble.lock().unwrap().clone()
    }

    pub async fn signed_in(&self) -> Result<bool> {
        Ok(self.client.is_authorized().await?)
    }

    pub async fn send_code(&self, phone: &str) -> Result<()> {
        let phone: String = phone.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
        let token = self.client.request_login_code(&phone, &self.api_hash).await.map_err(explain)?;
        self.login.lock().await.code = Some(token);
        Ok(())
    }

    /// Ask every few seconds until it's done: the answer changes once the phone has scanned it.
    pub async fn qr(&self) -> Result<Qr> {
        use tl::enums::auth::LoginToken as Token;
        let ask = tl::functions::auth::ExportLoginToken {
            api_id: self.api_id,
            api_hash: self.api_hash.clone(),
            except_ids: vec![],
        };
        let mut answer = self.client.invoke(&ask).await;
        if let Ok(Token::MigrateTo(m)) = &answer {
            // The account lives at another of Telegram's data centres.
            self.session.set_home_dc_id(m.dc_id).await?;
            answer = self.client.invoke(&tl::functions::auth::ImportLoginToken { token: m.token.clone() }).await;
        }
        match answer {
            Ok(Token::Token(t)) => Ok(Qr::Show(format!("tg://login?token={}", base64url(&t.token)))),
            Ok(Token::Success(_)) => {
                self.client.get_me().await?;
                Ok(Qr::Done(Step::Ready))
            }
            Ok(Token::MigrateTo(_)) => bail!("Telegram moved the sign-in twice. Try the phone number instead."),
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let password: tl::types::account::Password =
                    self.client.invoke(&tl::functions::account::GetPassword {}).await?.into();
                let token = PasswordToken::new(password);
                let hint = token.hint().unwrap_or_default().to_owned();
                self.login.lock().await.password = Some(token);
                Ok(Qr::Done(Step::Password(hint)))
            }
            Err(e) => Err(explain(e)),
        }
    }

    pub async fn submit_code(&self, code: &str) -> Result<Step> {
        let mut login = self.login.lock().await;
        let token = login.code.as_ref().context("Ask for a code first")?;
        match self.client.sign_in(token, code.trim()).await {
            Ok(_) => Ok(Step::Ready),
            Err(SignInError::PasswordRequired(p)) => {
                let hint = p.hint().unwrap_or_default().to_owned();
                login.password = Some(p);
                Ok(Step::Password(hint))
            }
            Err(SignInError::InvalidCode) => bail!("That code isn't right. Check it and try again."),
            Err(SignInError::SignUpRequired) => bail!("This number has no Telegram account yet."),
            Err(SignInError::Other(e)) => Err(explain(e)),
            Err(e) => Err(anyhow!("{e}")),
        }
    }

    pub async fn submit_password(&self, password: &str) -> Result<()> {
        let mut login = self.login.lock().await;
        let token = login.password.take().context("Enter the code first")?;
        match self.client.check_password(token, password).await {
            Ok(_) => Ok(()),
            Err(SignInError::InvalidPassword(p)) => {
                login.password = Some(p);
                bail!("That password isn't right.")
            }
            Err(SignInError::Other(e)) => Err(explain(e)),
            Err(e) => Err(anyhow!("{e}")),
        }
    }

    pub async fn sign_out(&self) -> Result<()> {
        self.client.sign_out().await?;
        Ok(())
    }

    pub async fn chats(&self) -> Result<Vec<Chat>> {
        let mut out = vec![];
        let mut dialogs = self.client.iter_dialogs();
        while let Some(dialog) = dialogs.next().await? {
            let peer = dialog.peer();
            let Some(id) = peer.id().bot_api_dialog_id() else { continue };
            let (title, kind) = match peer {
                Peer::User(u) if u.is_self() => ("Saved Messages".to_owned(), "Saved"),
                Peer::User(u) if u.deleted() => continue,
                Peer::User(u) => (u.full_name(), if u.is_bot() { "Bot" } else { "Chat" }),
                Peer::Group(_) => (peer.name().unwrap_or_default().to_owned(), "Group"),
                Peer::Channel(_) => (peer.name().unwrap_or_default().to_owned(), "Channel"),
                _ => continue,
            };
            // The peer's access key goes with the session, so its songs still play after a restart.
            out.push(Chat { id, title, kind });
        }
        // Saved Messages first, like the Android app.
        out.sort_by_key(|c| c.kind != "Saved");
        Ok(out)
    }

    async fn peer(&self, chat: i64) -> Result<grammers_session::types::PeerRef> {
        let id = PeerId::from_bot_api_dialog_id(chat).context("Unknown chat")?;
        self.session.peer_ref(id).await?.context("Open the chat list once so this chat can be found")
    }

    /// Every song in the chat, newest first: audio messages, then audio sent as files.
    pub async fn songs(&self, chat: i64, progress: impl Fn(usize)) -> Result<Vec<NewSong>> {
        let peer = self.peer(chat).await?;
        let mut found: Vec<(i32, NewSong)> = vec![];
        for filter in [
            tl::enums::MessagesFilter::InputMessagesFilterMusic,
            tl::enums::MessagesFilter::InputMessagesFilterDocument,
        ] {
            let mut messages = self.client.search_messages(peer).filter(filter);
            while let Some(m) = messages.next().await? {
                let Some(Media::Document(d)) = m.media() else { continue };
                let Some(song) = song_of(chat, m.id(), &d) else { continue };
                if !found.iter().any(|(id, _)| *id == m.id()) {
                    found.push((m.id(), song));
                    if found.len() % 20 == 0 {
                        progress(found.len());
                    }
                }
            }
        }
        found.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        Ok(found.into_iter().map(|(_, s)| s).collect())
    }

    /// The message's file, asked for again each time: Telegram's file links expire.
    pub async fn document(&self, key: &str) -> Result<Document> {
        let (chat, message) = key.split_once(':').context("Bad song key")?;
        let peer = self.peer(chat.parse()?).await?;
        let found = self.client.get_messages_by_id(peer, &[message.parse()?]).await?;
        match found.into_iter().flatten().next().and_then(|m| m.media()) {
            Some(Media::Document(d)) => Ok(d),
            _ => bail!("This song was deleted from Telegram"),
        }
    }

    /// Where backups go: the chat, or Saved Messages when it's 0.
    async fn backup_chat(&self, chat: i64) -> Result<i64> {
        match chat {
            0 => self.client.get_me().await?.id().bot_api_dialog_id().context("Saved Messages can't be found"),
            c => Ok(c),
        }
    }

    /// The backups in a chat, newest first.
    pub async fn backups(&self, chat: i64) -> Result<Vec<Backup>> {
        let chat = self.backup_chat(chat).await?;
        let mut messages = self
            .client
            .search_messages(self.peer(chat).await?)
            .query(MARK)
            .filter(tl::enums::MessagesFilter::InputMessagesFilterDocument);
        let mut found = vec![];
        while let Some(m) = messages.next().await? {
            let Some(Media::Document(d)) = m.media() else { continue };
            let name = d.name().unwrap_or_default();
            if is_backup(name) {
                found.push((m.id(), name.to_owned()));
            }
        }
        found.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        Ok(found.into_iter().map(|(id, name)| Backup { key: format!("{chat}:{id}"), name }).collect())
    }

    /// Sends a backup; the newest few are kept there, like the phone app does.
    pub async fn send_backup(&self, chat: i64, name: String, file: Vec<u8>) -> Result<()> {
        let id = self.backup_chat(chat).await?;
        let peer = self.peer(id).await?;
        let sent = self.client.upload_stream(&mut std::io::Cursor::new(&file), file.len(), name).await?;
        let message = self
            .client
            .send_message(peer, InputMessage::new().text(MARK).document(sent).mime_type("application/zip"))
            .await
            .map_err(explain)?;
        // The search may not list the new one yet.
        let old: Vec<i32> = self
            .backups(id)
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|b| b.key.rsplit_once(':')?.1.parse().ok())
            .filter(|m| *m != message.id())
            .skip(KEPT - 1)
            .collect();
        if !old.is_empty() {
            _ = self.client.delete_messages(peer, &old).await;
        }
        Ok(())
    }

    pub async fn fetch_backup(&self, key: &str) -> Result<Vec<u8>> {
        let document = self.document(key).await?;
        let (mut parts, mut all) = (self.client.iter_download(&document), vec![]);
        while let Some(p) = parts.next().await? {
            all.extend(p);
            if all.len() > 512 << 20 {
                bail!("This file is too big to be a backup");
            }
        }
        Ok(all)
    }

    pub async fn chunk(&self, document: &Document, index: usize) -> Result<Vec<u8>> {
        let mut part = self.client.iter_download(document).skip_chunks(index as i32);
        Ok(part.next().await?.unwrap_or_default())
    }
}

fn is_backup(name: &str) -> bool {
    name.starts_with("TeleMusic Backup") && name.ends_with(".zip")
}

fn song_of(chat: i64, message: i32, d: &Document) -> Option<NewSong> {
    let name = d.name().unwrap_or_default();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let ext = ext.to_ascii_lowercase();
    let mime = d.mime_type().unwrap_or_default();
    // Opus and WMA can't be decoded here.
    if ["opus", "wma"].contains(&ext.as_str()) || mime == "audio/opus" {
        return None;
    }
    if !AUDIO.contains(&ext.as_str()) && !mime.starts_with("audio/") {
        return None;
    }
    let title = d.audio_title().filter(|t| !t.trim().is_empty());
    let artist = d.performer().filter(|t| !t.trim().is_empty());
    let (title, artist) = match (title, artist) {
        (Some(t), a) => (t.to_owned(), a.unwrap_or("Unknown artist").to_owned()),
        // "Artist - Title.mp3"
        (None, None) if stem.contains(" - ") => {
            let (a, t) = stem.split_once(" - ").unwrap();
            (t.trim().to_owned(), a.trim().to_owned())
        }
        (None, a) => (stem.to_owned(), a.unwrap_or("Unknown artist").to_owned()),
    };
    if title.is_empty() {
        return None;
    }
    Some(NewSong {
        key: format!("{chat}:{message}"),
        title,
        artist,
        duration: d.duration().unwrap_or_default() as i64,
        size: d.size().unwrap_or_default() as i64,
        mime: mime.to_owned(),
        ..Default::default()
    })
}

/// "host:port", "socks5://user:password@host:port" or a tg://proxy link, as the connection wants it.
pub fn proxy_url(text: &str) -> Result<String> {
    let text = text.trim();
    if text.contains("proxy?") {
        return Ok(Proxy::read(text)?.link());
    }
    let address = text.strip_prefix("socks5://").unwrap_or(text);
    let port = address.rsplit_once(':').filter(|(host, _)| !host.is_empty()).and_then(|(_, p)| p.parse::<u16>().ok());
    if port.is_none() || address.contains('/') {
        bail!("Write the proxy as host:port or socks5://user:password@host:port, or paste a tg://proxy link.");
    }
    Ok(format!("socks5://{address}"))
}

fn base64url(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let n = part.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - part.len()));
        for i in 0..=part.len() {
            out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn explain(e: grammers_mtsender::InvocationError) -> anyhow::Error {
    if let grammers_mtsender::InvocationError::Rpc(rpc) = &e {
        let text = match rpc.name.as_str() {
            "PHONE_NUMBER_INVALID" => "That phone number isn't valid. Start with the country code, like +964.",
            "API_ID_INVALID" => "The api_id or api_hash isn't right.",
            "PHONE_CODE_EXPIRED" => "That code has expired. Ask for a new one.",
            "PHONE_NUMBER_BANNED" => "Telegram has banned this number.",
            "FLOOD_WAIT" => {
                return anyhow!(
                    "Too many tries. Telegram asks to wait {} minutes.",
                    rpc.value.unwrap_or(60).div_ceil(60)
                );
            }
            _ => return e.into(),
        };
        return anyhow!(text);
    }
    e.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reaches Telegram's servers without an account: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn connects_and_says_nobody_is_signed_in() {
        let file = std::env::temp_dir().join(format!("telemusic-tg-{}.json", std::process::id()));
        let tg = Telegram::connect(file.clone(), 1, "none".into(), None).unwrap();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(30), tg.signed_in()).await.expect("no answer");
        println!("signed in: {answer:?}");
        // The key agreed with the server was saved.
        assert!(std::fs::metadata(&file).unwrap().len() > 300);
        std::fs::remove_file(file).unwrap();
        assert!(!answer.unwrap());
    }

    #[tokio::test]
    async fn goes_through_the_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("socks5://{}", proxy.local_addr().unwrap());
        let file = std::env::temp_dir().join(format!("telemusic-proxy-{}.json", std::process::id()));
        let tg = Telegram::connect(file, 1, "none".into(), Some(url)).unwrap();
        let asked = async {
            let (mut c, _) = proxy.accept().await.unwrap();
            let mut hello = [0; 2];
            c.read_exact(&mut hello).await.unwrap();
            c.read_exact(&mut vec![0; hello[1] as usize]).await.unwrap();
            c.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 10];
            c.read_exact(&mut request).await.unwrap();
            c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            // Telegram's own first bytes follow once the proxy says yes.
            (request, c.read(&mut [0; 64]).await.unwrap())
        };
        let (request, sent) = tokio::select! {
            r = asked => r,
            _ = tg.signed_in() => panic!("gave up before using the proxy"),
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => panic!("never used the proxy"),
        };
        // SOCKS5, connect, an IPv4 address of Telegram's, port 443.
        assert_eq!((&request[..4], &request[4..6], &request[8..]), (&[5, 1, 0, 1][..], &[149, 154][..], &[1, 187][..]));
        assert!(sent > 0);
    }

    #[test]
    fn knows_backups() {
        assert!(is_backup("TeleMusic Backup 2026-01-31 09.05.zip"));
        assert!(!is_backup("Holiday.zip") && !is_backup("TeleMusic Backup notes.txt"));
    }

    #[test]
    fn encodes_the_qr_token() {
        assert_eq!(
            ["", "f", "fo", "foo", "foob"].map(|t| base64url(t.as_bytes())),
            ["", "Zg", "Zm8", "Zm9v", "Zm9vYg"]
        );
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn proxy_addresses() {
        assert_eq!(proxy_url(" 127.0.0.1:1080 ").unwrap(), "socks5://127.0.0.1:1080");
        assert_eq!(proxy_url("socks5://u:p@host:9").unwrap(), "socks5://u:p@host:9");
        assert_eq!(
            proxy_url("https://t.me/proxy?server=a&port=1&secret=00112233445566778899aabbccddeeff").unwrap(),
            "tg://proxy?server=a&port=1&secret=00112233445566778899aabbccddeeff"
        );
        for bad in ["tg://proxy?server=a&port=1&secret=b", "https://t.me/proxy?server=a", "host", "socks5://host:x"] {
            assert!(proxy_url(bad).is_err(), "{bad}");
        }
    }
}
