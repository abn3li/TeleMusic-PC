//! Home and Discover.
use super::downloads::here;
use super::rows::{model, row};
use super::{Core, View, with};
use crate::{
    App, Card, Mood, MoodGroup, Pick, Shelf,
    db::{Filter, Song, Sort},
    youtube,
};
use slint::{Color, Model};

impl Core {
    pub fn show_quick(&mut self) {
        let mut songs = self.db.songs(Filter::Recent, Sort::Added).unwrap_or_default();
        if self.offline {
            songs.retain(here);
        }
        songs.truncate(12);
        self.quick = songs.iter().map(|s| s.id).collect();
        self.app().set_quick(model(songs.iter().map(row).collect()));
        self.app().set_mix_arts(model(three_covers(&self.most_played())));
        self.app().set_forgotten_arts(model(three_covers(&self.forgotten())));
        let mut artists = self.db.groups("artist").unwrap_or_default();
        artists.retain(|a| a.0 != "Unknown artist");
        artists.sort_by_key(|a| std::cmp::Reverse(a.1));
        let artists = artists.into_iter().take(12).map(|(name, n, art, ..)| Card {
            id: "library-artist".into(),
            params: name.as_str().into(),
            title: name.into(),
            subtitle: if n == 1 { "1 song".into() } else { format!("{n} songs").into() },
            art: art.into(),
            round: true,
            ..Card::default()
        });
        self.app().set_top_artists(model(artists.collect()));
    }

    fn most_played(&self) -> Vec<Song> {
        self.playable(self.db.favourites(40))
    }

    fn forgotten(&self) -> Vec<Song> {
        self.playable(self.db.forgotten(50))
    }

    /// Without internet, only what's on this PC.
    fn playable(&self, songs: anyhow::Result<Vec<Song>>) -> Vec<Song> {
        songs.unwrap_or_default().into_iter().filter(|s| !self.offline || here(s)).collect()
    }

    /// YouTube's part of Home, as it is now.
    pub fn show_feed(&mut self) {
        let app = self.app();
        app.set_shelves(model(if self.offline { vec![] } else { self.home.clone() }));
        app.set_picks(model(if self.offline { vec![] } else { self.picks.clone() }));
    }

    pub fn show_home(&mut self) {
        self.show_quick();
        self.show_feed();
        if self.offline {
            self.app().set_moods(model(vec![]));
            self.app().set_mood(Mood::default());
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
                    c.take_home(shelves);
                    if shown {
                        c.show_feed();
                    }
                }
                Err(_) if shown && c.quick.is_empty() => {
                    c.app().set_empty_text("Couldn't reach YouTube Music. Your library still works.".into())
                }
                Err(_) => {}
            }
        });
    }

    pub fn take_home(&mut self, shelves: Vec<youtube::Shelf>) {
        (self.home, self.home_ids) = self.shelve(shelves);
        self.picks = top_picks(&self.home);
        for (shelf, ids) in self.home.iter_mut().zip(&mut self.home_ids) {
            lead_with_another(shelf, ids, &self.picks);
        }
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
        self.picks.retain(|p| p.card.id != id && !is_it(p.song));
        if self.view == View::Home {
            self.show_feed();
        }
    }

    /// Shows a mood's playlists on Home, in a new order each time. The one shown is put away.
    pub fn pick_mood(&mut self, mood: Mood) {
        let app = self.app();
        app.set_mood_cards(model(vec![]));
        app.set_mood_failed(false);
        if app.get_mood().params == mood.params {
            return app.set_mood(Mood::default());
        }
        app.set_mood(mood.clone());
        let params = mood.params.to_string();
        if self.mood_lists.contains_key(&params) {
            return self.show_mood(&params);
        }
        let (http, ask) = (self.http.clone(), params.clone());
        self.spawn(async move { youtube::page(&http, youtube::MOOD_PAGE, &ask).await }, move |c, r| {
            let mut seen = std::collections::HashSet::new();
            let cards = r.map(|p| p.cards).unwrap_or_default().into_iter();
            let cards: Vec<Card> =
                cards.filter(|k| !k.artist && seen.insert(k.id.clone())).map(super::rows::card).collect();
            if !cards.is_empty() {
                c.mood_lists.insert(params.clone(), cards);
            }
            // Another one may have been picked meanwhile.
            if c.app().get_mood().params == params.as_str() {
                c.show_mood(&params);
            }
        });
    }

    fn show_mood(&self, params: &str) {
        let mut cards = self.mood_lists.get(params).cloned().unwrap_or_default();
        for i in (1..cards.len()).rev() {
            cards.swap(i, rand::random_range(0..=i));
        }
        self.app().set_mood_failed(cards.is_empty());
        self.app().set_mood_cards(model(cards));
    }

    /// Plays a song from the large cards, then those of the others.
    fn play_pick(&mut self, song: i32) {
        let ids: Vec<i64> = self.picks.iter().filter(|p| p.song != 0).map(|p| p.song as i64).collect();
        if let Some(at) = ids.iter().position(|id| *id == song as i64) {
            self.play_list(ids, at)
        }
    }

    pub fn play_mix(&mut self) {
        let mut ids: Vec<i64> = self.most_played().iter().map(|s| s.id).collect();
        // The three played most come first, then the rest in any order.
        for i in (4..ids.len()).rev() {
            ids.swap(i, rand::random_range(3..=i));
        }
        self.play_list(ids, 0);
    }
}

/// The first three different covers, or none when there aren't as many.
fn three_covers(songs: &[Song]) -> Vec<slint::SharedString> {
    let mut arts: Vec<slint::SharedString> = vec![];
    for s in songs.iter().filter(|s| !s.art.is_empty()) {
        if arts.len() < 3 && !arts.iter().any(|a| a.as_str() == s.art) {
            arts.push(s.art.as_str().into());
        }
    }
    if arts.len() == 3 { arts } else { vec![] }
}

/// Six for the top of Home: songs from each shelf in turn, or albums and playlists where it has none.
fn top_picks(home: &[Shelf]) -> Vec<Pick> {
    const MOST: usize = 6;
    let mut picks: Vec<Pick> = vec![];
    let longest = home.iter().map(|s| s.songs.row_count()).max().unwrap_or(0);
    for (at, shelf) in (0..longest).flat_map(|at| home.iter().map(move |s| (at, s))) {
        if let Some(s) =
            shelf.songs.row_data(at).filter(|s| picks.len() < MOST && !picks.iter().any(|p| p.song == s.id))
        {
            picks.push(Pick {
                label: shelf.title.clone(),
                title: s.title,
                subtitle: s.artist,
                art: s.art,
                song: s.id,
                card: Card::default(),
            });
        }
    }
    if picks.is_empty() {
        let cards = home.iter().flat_map(|s| {
            // From the shelf's middle on: its first ones are in sight right below.
            let cards: Vec<Card> = s.cards.iter().filter(|k| !k.round).collect();
            let from = cards.len() / 2;
            cards.into_iter().skip(from).take(3).map(|k| (s.title.clone(), k))
        });
        picks = cards
            .take(MOST)
            .map(|(label, card)| Pick {
                label,
                title: card.title.clone(),
                subtitle: card.subtitle.clone(),
                art: card.art.clone(),
                song: 0,
                card,
            })
            .collect();
    }
    picks
}

/// Puts a song that isn't among the picks first, so its large cover isn't shown twice.
fn lead_with_another(shelf: &mut Shelf, ids: &mut [i64], picks: &[Pick]) {
    let mut songs: Vec<crate::SongRow> = shelf.songs.iter().collect();
    let other = songs.iter().position(|s| !picks.iter().any(|p| p.song == s.id));
    if let Some(at) = other.filter(|at| *at > 0 && songs.len() == ids.len()) {
        songs[..=at].rotate_right(1);
        ids[..=at].rotate_right(1);
        shelf.songs = model(songs);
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
    on!(app.on_play_forgotten, |c| {
        let ids = c.forgotten().iter().map(|s| s.id).collect();
        c.play_list(ids, 0)
    });
    on!(app.on_play_pick, |c, song| c.play_pick(song));
    on!(app.on_pick_mood, |c, mood| c.pick_mood(mood));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SongRow;

    fn shelf(title: &str, songs: &[i32], cards: &[&str]) -> Shelf {
        Shelf {
            title: title.into(),
            songs: model(songs.iter().map(|id| SongRow { id: *id, ..SongRow::default() }).collect()),
            cards: model(cards.iter().map(|id| Card { id: (*id).into(), ..Card::default() }).collect()),
        }
    }

    #[test]
    fn picks_take_turns_between_shelves() {
        let home = [shelf("A", &[1, 2, 3, 4], &[]), shelf("New", &[], &["x"]), shelf("B", &[1, 5], &[])];
        let picks = top_picks(&home);
        assert_eq!(picks.iter().map(|p| p.song).collect::<Vec<_>>(), [1, 2, 5, 3, 4]);
        assert_eq!(picks[2].label, "B");
        // Without songs: three of each shelf's cards, from its middle.
        let picks = top_picks(&[shelf("New", &[], &["x", "y", "z"]), shelf("Lists", &[], &["w"])]);
        assert_eq!(picks.iter().map(|p| p.card.id.as_str()).collect::<Vec<_>>(), ["y", "z", "w"]);
        assert!(top_picks(&[]).is_empty());
    }

    #[test]
    fn a_shelf_leads_with_a_song_not_picked() {
        let picks: Vec<Pick> = [1, 2].map(|song| Pick { song, ..Pick::default() }).to_vec();
        let (mut s, mut ids) = (shelf("A", &[1, 2, 3, 4], &[]), vec![1, 2, 3, 4]);
        lead_with_another(&mut s, &mut ids, &picks);
        assert_eq!(ids, [3, 1, 2, 4]);
        assert_eq!(s.songs.iter().map(|s| s.id).collect::<Vec<_>>(), [3, 1, 2, 4]);
        let (mut s, mut ids) = (shelf("A", &[1, 2], &[]), vec![1, 2]);
        lead_with_another(&mut s, &mut ids, &picks);
        assert_eq!(ids, [1, 2]);
    }
}
