//! Home and Discover.
use super::backups::local_time;
use super::downloads::here;
use super::rows::{model, row};
use super::{Core, View, with};
use crate::{
    App, Mood, MoodGroup,
    db::{Filter, Song, Sort},
    youtube,
};
use slint::{Color, Model};

pub const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

impl Core {
    pub fn show_quick(&mut self) {
        let mut songs = self.db.songs(Filter::Recent, Sort::Added).unwrap_or_default();
        if self.offline {
            songs.retain(here);
        }
        songs.truncate(8);
        self.quick = songs.iter().map(|s| s.id).collect();
        self.app().set_quick(model(songs.iter().map(row).collect()));
        // Your mix: three covers and two names from what's played most.
        let most: Vec<Song> =
            self.db.favourites(40).unwrap_or_default().into_iter().filter(|s| !self.offline || here(s)).collect();
        let (mut arts, mut names): (Vec<slint::SharedString>, Vec<&str>) = (vec![], vec![]);
        for s in &most {
            if arts.len() < 3 && !s.art.is_empty() && !arts.iter().any(|a| a.as_str() == s.art) {
                arts.push(s.art.as_str().into());
            }
            if names.len() < 3 && s.artist != "Unknown artist" && !names.contains(&s.artist.as_str()) {
                names.push(&s.artist);
            }
        }
        let names = match names[..] {
            [] => String::new(),
            [a] => a.into(),
            [a, b] => format!("{a} and {b}"),
            [a, b, ..] => format!("{a}, {b} and more"),
        };
        self.app().set_mix_names(names.into());
        self.app().set_mix_arts(model(if arts.len() == 3 { arts } else { vec![] }));
    }

    pub fn show_home(&mut self) {
        // Windows knows the hour; the greeting needs no more than that.
        let now = local_time();
        let hour = now[4];
        self.app().set_today(
            format!("{}, {} {}", DAYS[now[2] as usize % 7], MONTHS[(now[1].max(1) - 1) as usize % 12], now[3]).into(),
        );
        self.app().set_greeting(
            match hour {
                5..12 => "Good morning",
                12..17 => "Good afternoon",
                _ => "Good evening",
            }
            .into(),
        );
        self.show_quick();
        self.app().set_shelves(model(if self.offline { vec![] } else { self.home.clone() }));
        if self.offline {
            self.app().set_moods(model(vec![]));
            if self.quick.is_empty() {
                self.app().set_empty_text("Offline Mode is on. Songs on this PC are in Library.".into());
            }
            return;
        }
        self.load_moods();
        if !self.home.is_empty() {
            return;
        }
        self.app().set_loading(self.quick.is_empty());
        let (http, turn) = (self.http.clone(), self.account.turn);
        self.spawn(async move { youtube::home(&http).await }, move |c, r| {
            // Someone signed in or out meanwhile: this Home isn't theirs.
            if c.account.turn != turn {
                return;
            }
            let shown = c.view == View::Home && !c.offline;
            if shown {
                c.app().set_loading(false);
            }
            match r {
                Ok(shelves) => {
                    (c.home, c.home_ids) = c.shelve(shelves);
                    if shown {
                        c.app().set_shelves(model(c.home.clone()));
                    }
                }
                Err(_) if shown && c.quick.is_empty() => {
                    c.app().set_empty_text("Couldn't reach YouTube Music. Your library still works.".into())
                }
                Err(_) => {}
            }
        });
    }

    pub fn load_moods(&mut self) {
        if self.app().get_moods().row_count() > 0 {
            return;
        }
        let http = self.http.clone();
        self.spawn(async move { youtube::moods(&http).await }, |c, r| {
            let mood = |m: youtube::Mood| Mood {
                title: m.title.into(),
                params: m.params.into(),
                color: Color::from_argb_encoded(m.color | 0xFF00_0000),
            };
            let groups = r.unwrap_or_default().into_iter().map(|(title, moods)| MoodGroup {
                title: title.into(),
                moods: model(moods.into_iter().map(mood).collect()),
            });
            let groups: Vec<MoodGroup> = groups.collect();
            if let (Some(first), false) = (groups.first(), c.offline) {
                c.app().set_moods(first.moods.clone());
                c.app().set_mood_groups(model(groups));
            }
        });
    }

    pub fn show_discover(&mut self) {
        self.app().set_list_title("Discover".into());
        self.app().set_shelves(model(if self.offline { vec![] } else { self.discover.clone() }));
        if self.offline {
            self.app().set_mood_groups(model(vec![]));
            self.app().set_empty_text("Offline Mode is on.".into());
            return;
        }
        self.load_moods();
        if !self.discover.is_empty() {
            return;
        }
        self.app().set_loading(true);
        let http = self.http.clone();
        self.spawn(async move { youtube::discover(&http).await }, |c, r| {
            let shown = c.view == View::Discover;
            if shown {
                c.app().set_loading(false);
            }
            match r {
                Ok(shelves) => {
                    (c.discover, c.discover_ids) = c.shelve(shelves);
                    if shown {
                        c.app().set_shelves(model(c.discover.clone()));
                    }
                }
                Err(_) if shown => c.app().set_empty_text("Couldn't reach YouTube Music.".into()),
                Err(_) => {}
            }
        });
    }

    /// Takes a song or a card off Home, once YouTube knows it isn't wanted.
    fn not_interested(&mut self, id: String) {
        let Some(key) = self.hides.get(&id).cloned() else { return };
        let http = self.http.clone();
        self.spawn(async move { youtube::not_interested(&http, &key).await }, move |c, r| match r {
            Ok(()) => {
                c.hides.remove(&id);
                c.off_home(&id);
                c.toast("Removed from Home. YouTube will show less like it.")
            }
            Err(e) => c.toast(format!("Couldn't tell YouTube: {e:#}")),
        });
    }

    fn off_home(&mut self, id: &str) {
        let is_it = |s: i32| self.db.song(s as i64).is_some_and(|s| s.key == id);
        for (shelf, ids) in self.home.iter_mut().zip(&mut self.home_ids) {
            let at = shelf.songs.iter().position(|s| is_it(s.id));
            if let Some(at) = at.filter(|a| *a < ids.len()) {
                ids.remove(at);
                shelf.songs = model(shelf.songs.iter().enumerate().filter(|s| s.0 != at).map(|s| s.1).collect());
            }
            if shelf.cards.iter().any(|k| k.id == id) {
                shelf.cards = model(shelf.cards.iter().filter(|k| k.id != id).collect());
            }
        }
        let empty = |s: &crate::Shelf| s.songs.row_count() + s.cards.row_count() == 0;
        let (home, ids) = (std::mem::take(&mut self.home), std::mem::take(&mut self.home_ids));
        (self.home, self.home_ids) = home.into_iter().zip(ids).filter(|s| !empty(&s.0)).unzip();
        if self.view == View::Home && !self.offline {
            self.app().set_shelves(model(self.home.clone()));
        }
    }

    pub fn play_mix(&mut self) {
        let mut ids: Vec<i64> = self
            .db
            .favourites(40)
            .unwrap_or_default()
            .iter()
            .filter(|s| !self.offline || here(s))
            .map(|s| s.id)
            .collect();
        // The three played most come first, then the rest in any order.
        for i in (4..ids.len()).rev() {
            ids.swap(i, rand::random_range(3..=i));
        }
        self.play_list(ids, 0);
    }
}

pub fn connect(app: &App) {
    on!(app.on_play_shelf, |c, shelf, i| {
        let shown = match c.view {
            View::Home => &c.home_ids,
            View::Discover => &c.discover_ids,
            _ => &c.shelves,
        };
        if let Some(ids) = shown.get(shelf as usize).cloned() {
            c.play_list(ids, i as usize)
        }
    });
    on!(app.on_hide_song, |c, id| {
        if let Some(s) = c.db.song(id as i64) {
            c.not_interested(s.key)
        }
    });
    on!(app.on_hide_card, |c, card| c.not_interested(card.id.into()));
    on!(app.on_play_quick, |c, i| c.play_list(c.quick.clone(), i as usize));
    on!(app.on_play_mix, |c| c.play_mix());
}
