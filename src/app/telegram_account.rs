//! Signing in to Telegram, its chats, and the songs in them.
use super::rows::model;
use super::{Core, on_ui, with};
use crate::{
    App, Chat,
    db::Source,
    telegram::{self, Qr, Step, Telegram},
};
use anyhow::Result;
use slint::Image;
use std::{future::Future, sync::Arc, time::Duration};

pub fn qr_picture(link: &str) -> Option<Image> {
    let code = qrcode::QrCode::new(link).ok()?;
    let side = code.width() as u32;
    let mut p = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(side, side);
    for (px, c) in p.make_mut_slice().iter_mut().zip(code.to_colors()) {
        let v = if c == qrcode::Color::Dark { 0 } else { 255 };
        *px = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
    }
    Some(Image::from_rgba8(p))
}

impl Core {
    pub fn tg_state(&self, state: &str) {
        let app = self.app();
        app.set_tg_state(state.into());
        app.set_tg_error("".into());
        app.set_tg_busy(false);
    }

    pub fn connect_telegram(&mut self) {
        let (Some(id), Some(hash)) =
            (self.db.setting("api_id").and_then(|v| v.parse().ok()), self.db.secret("api_hash"))
        else {
            self.tg_state("setup");
            return;
        };
        self.qr += 1;
        if self.offline {
            self.tg_state(if self.db.setting("tg_signed_in").as_deref() == Some("1") { "ready" } else { "phone" });
            self.app().set_tg_error("Offline Mode is on.".into());
            return;
        }
        self.tg_state("connecting");
        let proxy = self.db.secret("tg_proxy").filter(|p| !p.is_empty());
        let made = {
            let _in_runtime = self.rt.enter();
            Telegram::connect(self.data.join("telegram.bin"), id, hash, proxy)
        };
        let tg = match made {
            Ok(tg) => Arc::new(tg),
            Err(e) => {
                self.tg_state("phone");
                self.app().set_tg_error(format!("{e:#}").into());
                return;
            }
        };
        self.tg = Some(tg.clone());
        let check = async move { tokio::time::timeout(Duration::from_secs(25), tg.signed_in()).await };
        self.spawn(check, |c, r| match r {
            Ok(Ok(true)) => {
                _ = c.db.set_setting("tg_signed_in", "1");
                c.tg_state("ready");
            }
            Ok(Ok(false)) => c.tg_state("phone"),
            _ => {
                // Offline: stay signed in, and connect when a song or chat is asked for.
                c.tg_state(if c.db.setting("tg_signed_in").as_deref() == Some("1") { "ready" } else { "phone" });
                let why = c.tg.as_ref().and_then(|t| t.proxy_trouble());
                c.app().set_tg_error(
                    why.unwrap_or(
                        "Couldn't reach Telegram. Some networks block it: turn on a VPN, or set a proxy below.".into(),
                    )
                    .into(),
                );
            }
        });
    }

    /// Runs a sign-in step, with its button off meanwhile and any refusal shown under it.
    pub fn tg_step<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
        &mut self,
        step: impl FnOnce(Arc<Telegram>) -> F,
        then: impl FnOnce(&mut Core, T) + Send + 'static,
    ) {
        let Some(tg) = self.tg.clone() else { return };
        self.app().set_tg_busy(true);
        self.app().set_tg_error("".into());
        let work = step(tg);
        self.spawn(async move { tokio::time::timeout(Duration::from_secs(60), work).await }, |c, r| {
            c.app().set_tg_busy(false);
            match r {
                Ok(Ok(v)) => then(c, v),
                Ok(Err(e)) => c.app().set_tg_error(format!("{e:#}").into()),
                Err(_) => c.app().set_tg_error(
                    "Telegram isn't answering. If your network blocks it, turn on a VPN or set a proxy below.".into(),
                ),
            }
        });
    }

    pub fn signed_in(&mut self) {
        _ = self.db.set_setting("tg_signed_in", "1");
        self.tg_state("ready");
        self.load_chats();
    }

    pub fn load_chats(&mut self) {
        self.tg_step(
            |tg| async move { tg.chats().await },
            |c, chats| {
                let rows = chats.into_iter().map(|x| Chat {
                    id: x.id.to_string().into(),
                    title: x.title.into(),
                    kind: x.kind.into(),
                });
                c.app().set_chats(model(rows.collect()));
            },
        );
    }

    /// Adds a chat's songs to the library.
    pub fn sync_chat(&mut self, id: i64, title: String) {
        let Some(tg) = self.tg.clone() else { return };
        self.app().set_tg_busy(true);
        self.app().set_tg_error("".into());
        self.app().set_sync_text(format!("Looking for songs in {title}...").into());
        let work = async move {
            tg.songs(id, |n| on_ui(move |c| c.app().set_sync_text(format!("Found {n} songs...").into()))).await
        };
        self.spawn(work, move |c, r| {
            c.app().set_tg_busy(false);
            c.app().set_sync_text("".into());
            if let Ok(songs) = &r {
                c.chat_seen(id, songs);
            }
            match r.and_then(|songs| c.db.upsert_all(Source::Telegram, &songs, true)) {
                Ok(ids) => {
                    c.app().set_sync_text(format!("{title}: {} songs in your library.", ids.len()).into());
                    c.refresh();
                    c.fill_info();
                }
                Err(e) => c.app().set_tg_error(format!("Sync failed: {e:#}").into()),
            }
        });
    }

    pub fn forget_telegram(&mut self) {
        self.tg = None;
        _ = self.db.set_setting("tg_signed_in", "0");
        _ = std::fs::remove_file(self.data.join("telegram.bin"));
        self.app().set_chats(model(vec![]));
        self.app().set_sync_text("".into());
        self.connect_telegram();
    }

    pub fn qr_start(&mut self) {
        self.qr += 1;
        let turn = self.qr;
        self.tg_step(|tg| async move { tg.qr().await }, move |c, answer| c.qr_answer(turn, answer));
    }

    pub fn qr_answer(&mut self, turn: u64, answer: Qr) {
        if self.qr != turn {
            return;
        }
        match answer {
            Qr::Show(link) => {
                if self.app().get_tg_state() != "qr" {
                    self.tg_state("qr");
                }
                if let Some(picture) = qr_picture(&link) {
                    self.app().set_tg_qr(picture);
                }
                let Some(tg) = self.tg.clone() else { return };
                let again = async move {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    tg.qr().await
                };
                self.spawn(again, move |c, r| match r {
                    Ok(answer) => c.qr_answer(turn, answer),
                    Err(e) if c.qr == turn => {
                        c.tg_state("phone");
                        c.app().set_tg_error(format!("{e:#}").into());
                    }
                    Err(_) => {}
                });
            }
            Qr::Done(Step::Ready) => self.signed_in(),
            Qr::Done(Step::Password(hint)) => {
                self.app().set_tg_hint(hint.into());
                self.tg_state("password");
            }
        }
    }
}

pub fn connect(app: &App) {
    on!(app.on_tg_setup, |c, id, hash| {
        if id.trim().parse::<i32>().is_err() {
            c.app().set_tg_error("api_id is a number.".into());
        } else {
            _ = c.db.set_setting("api_id", id.trim());
            _ = c.db.set_secret("api_hash", hash.trim());
            c.connect_telegram()
        }
    });
    on!(app.on_tg_restart, |c| {
        c.tg = None;
        c.tg_state("setup")
    });
    on!(app.on_set_proxy, |c, text| {
        match if text.trim().is_empty() { Ok(String::new()) } else { telegram::proxy_url(&text) } {
            Ok(url) => {
                _ = c.db.set_secret("tg_proxy", &url);
                c.app().set_tg_proxy(url.into());
                c.toast("Proxy saved");
                c.connect_telegram()
            }
            Err(e) => c.app().set_tg_error(e.to_string().into()),
        }
    });
    on!(app.on_tg_retry, |c| c.connect_telegram());
    on!(app.on_tg_phone, |c, phone| c
        .tg_step(|tg| async move { tg.send_code(&phone).await }, |c, _| c.tg_state("code")));
    on!(app.on_tg_code, |c, code| c.tg_step(
        |tg| async move { tg.submit_code(&code).await },
        |c, step| match step {
            Step::Ready => c.signed_in(),
            Step::Password(hint) => {
                c.app().set_tg_hint(hint.into());
                c.tg_state("password")
            }
        }
    ));
    on!(app.on_tg_password, |c, p| c.tg_step(|tg| async move { tg.submit_password(&p).await }, |c, _| c.signed_in()));
    on!(app.on_tg_sign_out, |c| c.tg_step(|tg| async move { tg.sign_out().await }, |c, _| c.forget_telegram()));
    on!(app.on_load_chats, |c| c.load_chats());
    on!(app.on_sync_chat, |c, chat| {
        if let Ok(id) = chat.id.parse() {
            c.sync_chat(id, chat.title.into())
        }
    });
    on!(app.on_tg_qr_start, |c| c.qr_start());
}
