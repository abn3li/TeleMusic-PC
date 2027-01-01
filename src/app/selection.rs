//! Several songs picked at once, and what can be done with them.
use super::{Core, with};
use crate::App;
use slint::Model;

impl Core {
    /// A song from a menu, or all the selected ones.
    pub fn meant(&self, song: i32) -> Vec<i64> {
        match song {
            0 => vec![],
            -1 => self.shown().iter().map(|s| s.id).filter(|id| self.selected.contains(id)).collect(),
            id => vec![id as i64],
        }
    }

    pub fn select(&mut self, id: i64) {
        // In a chat, what's in the library already can't be picked.
        let rows = self.app().get_songs();
        if rows.iter().any(|r| r.id as i64 == id && r.mark == "In library") {
            return;
        }
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
        for i in 0..rows.row_count() {
            if let Some(mut r) = rows.row_data(i).filter(|r| r.id as i64 == id) {
                r.selected = self.selected.contains(&id);
                rows.set_row_data(i, r);
            }
        }
        self.app().set_selected_count(self.selected.len() as i32);
    }

    pub fn select_none(&mut self) {
        if !self.selected.is_empty() {
            self.selected.clear();
            self.app().set_selected_count(0);
            self.show_rows();
        }
    }

    pub fn on_selected(&mut self, what: &str) {
        let ids = self.meant(-1);
        match what {
            "play" => self.play_list(ids, 0),
            "next" => {
                let n = ids.len();
                for id in ids {
                    let id = self.own_first(vec![id], 0)[0];
                    if self.queue.play_next(id) {
                        self.start_current();
                    }
                }
                self.show_queue();
                self.toast(format!("{n} songs play next"));
            }
            "like" => {
                for id in ids {
                    self.set_like(id, true);
                }
            }
            "download" => {
                for id in ids {
                    if self.db.song(id).is_some_and(|s| !s.downloaded) {
                        self.download(id);
                    }
                }
            }
            "keep" => self.keep_songs(ids),
            "keep-all" => self.keep_songs(self.shown().iter().map(|s| s.id).collect()),
            "remove" => {
                let n = ids.len();
                for id in ids {
                    self.remove(id);
                }
                self.toast(format!("Removed {n} songs from your library"));
            }
            _ => {}
        }
        self.select_none();
    }
}

pub fn connect(app: &App) {
    on!(app.on_select, |c, id| c.select(id as i64));
    on!(app.on_select_none, |c| c.select_none());
    on!(app.on_on_selected, |c, what| c.on_selected(&what));
}
