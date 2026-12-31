//! Saving the library to one file or a Telegram chat, and bringing it back.
use super::rows::model;
use super::{Core, with};
use crate::{App, Fact, backup, telegram::Telegram};
use std::{future::Future, sync::Arc, time::Duration};

#[repr(C)]
#[derive(Default)]
pub struct SystemTime([u16; 8]); // year, month, weekday, day, hour, minute, second, ms

#[cfg(windows)]
pub fn local_time() -> [u16; 8] {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
    }
    let mut t = SystemTime::default();
    // SAFETY: SystemTime has the layout of SYSTEMTIME, and Windows only writes into it.
    unsafe { GetLocalTime(&mut t) };
    t.0
}

#[cfg(not(windows))]
pub fn local_time() -> [u16; 8] {
    [2000, 1, 0, 1, 12, 0, 0, 0]
}

/// "TeleMusic Backup 2026-01-31 09.05.zip" as a date and time.
pub fn backup_date(name: &str) -> String {
    name.trim_start_matches("TeleMusic Backup").trim_end_matches(".zip").trim().replace('.', ":")
}

pub fn local_stamp() -> String {
    let t = local_time();
    format!("{}-{:02}-{:02} {:02}.{:02}", t[0], t[1], t[3], t[4], t[5])
}

impl Core {
    pub fn backup(&mut self) {
        let name = format!("TeleMusic Backup {}.zip", local_stamp());
        let pick = async move {
            rfd::AsyncFileDialog::new().set_file_name(name).add_filter("TeleMusic backup", &["zip"]).save_file().await
        };
        self.spawn(pick, |c, file| {
            let Some(file) = file else { return };
            let text = match backup::save(&c.db, file.path()) {
                Ok((songs, lists)) => format!("Saved {songs} songs and {lists} playlists to {}", file.path().display()),
                Err(e) => format!("Couldn't save the backup: {e:#}"),
            };
            c.app().set_backup_text(text.into());
        });
    }

    /// Something about backups on Telegram, with how it went told on the Backup page.
    pub fn tg_backup<T: Send + 'static, F: Future<Output = anyhow::Result<T>> + Send + 'static>(
        &mut self,
        doing: &str,
        step: impl FnOnce(Arc<Telegram>) -> F,
        then: impl FnOnce(&mut Core, T) + Send + 'static,
    ) {
        let app = self.app();
        let Some(tg) = self.tg.clone().filter(|_| app.get_tg_state() == "ready" && !self.offline) else {
            app.set_backup_text("Sign in to Telegram first, on the Telegram page.".into());
            return;
        };
        app.set_backup_busy(true);
        app.set_backup_text(doing.into());
        let work = step(tg);
        self.spawn(async move { tokio::time::timeout(Duration::from_secs(300), work).await }, |c, r| {
            c.app().set_backup_busy(false);
            match r {
                Ok(Ok(v)) => then(c, v),
                Ok(Err(e)) => c.app().set_backup_text(format!("{e:#}").into()),
                Err(_) => c.app().set_backup_text("Telegram isn't answering.".into()),
            }
        });
    }

    /// The chat backups go to, 0 for Saved Messages.
    pub fn backup_chat(&self) -> i64 {
        self.db.setting("backup_chat").and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    pub fn backup_to_telegram(&mut self) {
        let name = format!("TeleMusic Backup {}.zip", local_stamp());
        let part = self.data.join("backup.tmp");
        let made = backup::save(&self.db, &part).and_then(|n| Ok((n, std::fs::read(&part)?)));
        _ = std::fs::remove_file(part);
        let ((songs, lists), file) = match made {
            Ok(m) => m,
            Err(e) => return self.app().set_backup_text(format!("Couldn't make the backup: {e:#}").into()),
        };
        let chat = self.backup_chat();
        self.tg_backup(
            "Backing up...",
            |tg| async move { tg.send_backup(chat, name, file).await },
            move |c, ()| {
                c.app().set_backup_text(
                    format!("Backed up {songs} songs and {lists} playlists to {}.", c.app().get_backup_place()).into(),
                );
            },
        );
    }

    pub fn find_backups(&mut self) {
        let chat = self.backup_chat();
        self.tg_backup(
            "Looking for backups...",
            |tg| async move { tg.backups(chat).await },
            |c, found| {
                let text = if found.is_empty() {
                    format!("There are no backups in {}.", c.app().get_backup_place())
                } else {
                    String::new()
                };
                c.app().set_backup_text(text.into());
                c.app().set_tg_backups(model(
                    found
                        .into_iter()
                        .map(|b| Fact { name: backup_date(&b.name).into(), value: b.key.into() })
                        .collect(),
                ));
            },
        );
    }

    pub fn restore_from_telegram(&mut self, key: String) {
        let part = self.data.join("restore.tmp");
        self.tg_backup(
            "Restoring...",
            |tg| async move { tg.fetch_backup(&key).await },
            move |c, file| {
                match std::fs::write(&part, file) {
                    Ok(()) => c.restore_file(&part),
                    Err(e) => c.app().set_backup_text(e.to_string().into()),
                }
                _ = std::fs::remove_file(part);
            },
        );
    }

    pub fn set_backup_place(&mut self, chat: crate::Chat) {
        let saved = chat.kind == "Saved";
        _ = self.db.set_setting("backup_chat", if saved { "0" } else { &chat.id });
        _ = self.db.set_setting("backup_place", if saved { "" } else { &chat.title });
        self.app().set_tg_backups(model(vec![]));
        self.show_backup_place();
    }

    pub fn show_backup_place(&self) {
        let name = self.db.setting("backup_place").filter(|n| !n.is_empty()).unwrap_or("Saved Messages".into());
        self.app().set_backup_place(name.into());
    }

    pub fn restore(&mut self) {
        let pick = async { rfd::AsyncFileDialog::new().add_filter("TeleMusic backup", &["zip"]).pick_file().await };
        self.spawn(pick, |c, file| {
            let Some(file) = file else { return };
            c.restore_file(file.path())
        });
    }

    pub fn restore_file(&mut self, file: &std::path::Path) {
        let text = match backup::restore(&self.db, file) {
            Ok(r) => {
                let rest = match r.skipped {
                    0 => String::new(),
                    n => format!(" {n} songs were left out: their files aren't on this PC."),
                };
                format!("Restored {} songs and {} playlists.{rest}", r.songs, r.playlists)
            }
            Err(e) => format!("{e:#}"),
        };
        self.app().set_backup_text(text.into());
        self.refresh();
        self.fill_info();
    }
}

pub fn connect(app: &App) {
    on!(app.on_backup, |c| c.backup());
    on!(app.on_restore, |c| c.restore());
    on!(app.on_backup_to_telegram, |c| c.backup_to_telegram());
    on!(app.on_find_backups, |c| c.find_backups());
    on!(app.on_restore_from_telegram, |c, key| c.restore_from_telegram(key.into()));
    on!(app.on_set_backup_place, |c, chat| c.set_backup_place(chat));
}
