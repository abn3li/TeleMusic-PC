//! One Telegram chat's songs, to hear and to pick which ones go to the library.
use super::rows::model;
use super::{Core, View, on_ui, with};
use crate::{
    App,
    db::{NewSong, Source},
};

/// The message's number, from a song's "chat:message".
fn message(key: &str) -> i64 {
    key.rsplit_once(':').and_then(|k| k.1.parse().ok()).unwrap_or(0)
}

impl Core {
    pub fn show_chat(&mut self, chat: i64, title: &str) {
        let app = self.app();
        app.set_list_title(title.into());
        app.set_picking(true);
        self.all_rows.clear();
        self.new_in_chat.clear();
        let Some(tg) = self.tg.clone() else {
            let why = if self.offline { "Offline Mode is on." } else { "Sign in to Telegram in Settings first." };
            self.app().set_empty_text(why.into());
            return;
        };
        self.app().set_loading(true);
        let visit = self.visit;
        let count = move |n: usize| {
            on_ui(move |c| {
                if c.visit == visit {
                    c.app().set_list_length(format!("Found {n} songs...").into())
                }
            })
        };
        self.spawn(async move { tg.songs(chat, count).await }, move |c, r| {
            if c.visit != visit {
                return;
            }
            c.app().set_loading(false);
            match r {
                Ok(songs) => c.chat_arrived(chat, &songs),
                Err(e) => c.app().set_empty_text(format!("Couldn't open this chat: {e:#}").into()),
            }
        });
    }

    /// The songs get a place in the database, so they can be played, but not yet in the library.
    pub fn chat_arrived(&mut self, chat: i64, songs: &[NewSong]) {
        let ids = self.db.upsert_all(Source::Telegram, songs, false).unwrap_or_default();
        self.all_rows = ids.iter().filter_map(|id| self.db.song(*id)).collect();
        let seen = self.chat_seen(chat, songs);
        self.new_in_chat =
            self.all_rows.iter().filter(|s| seen.is_some_and(|n| message(&s.key) > n)).map(|s| s.id).collect();
        if songs.is_empty() {
            self.app().set_empty_text("No songs in this chat.".into());
        }
        self.show_rows();
    }

    /// Remembers the newest song seen in the chat, and says which one it was before.
    pub fn chat_seen(&self, chat: i64, songs: &[NewSong]) -> Option<i64> {
        let key = format!("chat_seen:{chat}");
        let before = self.db.setting(&key).and_then(|v| v.parse().ok());
        if let Some(newest) = songs.iter().map(|s| message(&s.key)).max() {
            _ = self.db.set_setting(&key, &newest.max(before.unwrap_or(0)).to_string());
        }
        before
    }

    /// Puts songs of the open page in the library.
    pub fn keep_songs(&mut self, ids: Vec<i64>) {
        let had = self.db.in_library();
        let new: Vec<i64> = ids.into_iter().filter(|id| !had.contains(id)).collect();
        for id in &new {
            _ = self.db.add_to_library(*id);
        }
        self.toast(match new.len() {
            0 => "These are in your library already".into(),
            1 => "Added 1 song to your library".into(),
            n => format!("Added {n} songs to your library"),
        });
        self.show_counts();
        self.show_rows();
        self.fill_info();
    }
}

pub fn connect(app: &App) {
    on!(app.on_pick_from_chat, |c, chat| {
        if let Ok(id) = chat.id.parse() {
            c.app().set_songs(model(vec![]));
            c.open(View::Chat { id, title: chat.title.into() })
        }
    });
}
