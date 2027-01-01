//! The library page and changes to the songs in it: likes, removals, playlists, files on this PC.
use super::downloads::here;
use super::rows::{model, row};
use super::{Core, View, on_ui, with};
use crate::{
    App, Card, art,
    db::{Filter, NewSong, Sort, Source},
    player, youtube,
};
use slint::Model;
use std::{path::Path, time::Duration};

/// Cards the user pinned are kept as this: what they are and which.
fn pin_of(card: &Card) -> String {
    format!("{} {}", card.id, card.params)
}

pub const LIBRARY_SORTS: [&str; 3] = ["Date added", "Name", "Most songs"];

pub fn scan(root: &Path) -> Vec<NewSong> {
    let mut out = vec![];
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| {
                ["mp3", "flac", "m4a", "ogg", "wav", "aac", "aiff"].iter().any(|k| e.eq_ignore_ascii_case(k))
            }) {
                out.extend(player::read_tags(&path).ok());
            }
        }
    }
    out
}

/// A picture copied here to be a playlist's cover goes when it's no longer one.
fn drop_own_picture(cover: &str) {
    if let Some(p) = cover.strip_prefix("file:").map(Path::new)
        && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("playlist-"))
    {
        _ = std::fs::remove_file(p);
    }
}

impl Core {
    /// Covers to choose from for the open playlist: its songs'.
    fn cover_open(&mut self) {
        let mut arts: Vec<slint::SharedString> = vec![];
        for s in self.all_rows.iter().filter(|s| !s.art.is_empty()) {
            if arts.len() < 60 && !arts.iter().any(|a| a.as_str() == s.art) {
                arts.push(s.art.as_str().into());
            }
        }
        self.app().set_edit_choices(model(arts));
        self.app().set_dialog("cover".into());
    }

    /// "" goes back to the cover of one of its songs.
    fn cover_set(&mut self, list: i64, art: &str) {
        let old = self.db.playlist_cover(list);
        _ = self.db.set_playlist_cover(list, art);
        if old != art {
            drop_own_picture(&old);
        }
        self.app().set_dialog("".into());
        self.refresh();
    }

    fn cover_picture(&mut self, list: i64) {
        let folder = self.data.join("covers");
        let work = async move {
            let file =
                rfd::AsyncFileDialog::new().add_filter("Pictures", &["jpg", "jpeg", "png", "webp"]).pick_file().await?;
            let kept = folder.join(format!("playlist-{list}-{:08x}", rand::random::<u32>()));
            let copy = async {
                tokio::fs::create_dir_all(&folder).await?;
                tokio::fs::copy(file.path(), &kept).await
            };
            Some(copy.await.map(|_| kept))
        };
        self.spawn(work, move |c, r| match r {
            Some(Ok(p)) => c.cover_set(list, &format!("file:{}", p.display())),
            Some(Err(_)) => c.toast("Couldn't read this picture"),
            None => {}
        });
    }

    /// A tab's cards, each with how new it is and how many songs it has. Among all kinds, it says which it is.
    fn cards_of(&self, kind: &str, among_all: bool) -> Vec<(i64, i64, Card)> {
        let count = |n: i64| if n == 1 { "1 song".to_owned() } else { format!("{n} songs") };
        let about = |what: &str, text: String| if among_all { format!("{what} • {text}") } else { text };
        let mut cards: Vec<(i64, i64, Card)> = if kind == "Playlists" {
            let lists = self.db.playlists().unwrap_or_default().into_iter();
            lists
                .map(|(id, name, n, art)| {
                    let card = Card {
                        id: "library-playlist".into(),
                        params: id.to_string().into(),
                        title: name.into(),
                        subtitle: about("Playlist", count(n)).into(),
                        icon: if art.is_empty() { "playlist" } else { "" }.into(),
                        art: art.into(),
                        ..Card::default()
                    };
                    (id, n, card)
                })
                .collect()
        } else {
            let one = if kind == "Artists" { "artist" } else { "album" };
            let groups = self.db.groups(one).unwrap_or_default().into_iter();
            groups
                .map(|(name, n, art, added, by)| {
                    let card = Card {
                        id: format!("library-{one}").into(),
                        params: name.as_str().into(),
                        title: name.into(),
                        subtitle: match one {
                            "artist" => about("Artist", count(n)),
                            _ if among_all => about("Album", by),
                            _ => count(n),
                        }
                        .into(),
                        art: art.into(),
                        round: one == "artist",
                        ..Card::default()
                    };
                    (added, n, card)
                })
                .collect()
        };
        // The account's own come after, in the order YouTube gives them.
        cards.extend(self.yt_cards(kind).into_iter().map(|c| (0, 0, c)));
        cards
    }

    fn sort_cards(&self, cards: &mut [(i64, i64, Card)]) {
        match self.library_sort {
            0 => cards.sort_by_key(|c| std::cmp::Reverse(c.0)),
            1 => cards.sort_by_cached_key(|c| crate::db::fold(&c.2.title)),
            _ => cards.sort_by_key(|c| std::cmp::Reverse(c.1)),
        }
    }

    /// The lists that fill themselves.
    fn own_lists(&self) -> [(i64, i64, Card); 3] {
        let (_, telegram, downloads) = self.db.counts();
        let liked = self.liked(Sort::Added).0.len() as i64;
        let lists = [
            ("liked", "Liked Songs", liked),
            ("telegram", "Telegram Songs", telegram),
            ("downloads", "Downloads", downloads),
        ];
        lists.map(|(id, title, n)| {
            let card = Card {
                id: format!("library-{id}").into(),
                title: title.into(),
                subtitle: if n == 1 { "1 song".into() } else { format!("{n} songs").into() },
                icon: id.into(),
                ..Card::default()
            };
            (0, n, card)
        })
    }

    pub fn show_library(&mut self) {
        self.load_yt_library();
        // "Songs" is a list of its own.
        let kind = match self.library_kind.as_str() {
            k @ ("Albums" | "Playlists" | "Artists") => k,
            _ => "All",
        };
        let all = kind == "All";
        let mut cards = self.cards_of(if all { "Playlists" } else { kind }, all);
        self.sort_cards(&mut cards);
        if all {
            let mut rest = self.cards_of("Albums", true);
            rest.extend(self.cards_of("Artists", true));
            self.sort_cards(&mut rest);
            cards.extend(rest);
        }
        if all || kind == "Playlists" {
            cards.splice(0..0, self.own_lists());
        }
        // Pinned ones stand first, the last one pinned before the others.
        let pins = self.pins();
        for c in &mut cards {
            c.2.pinned = pins.contains(&pin_of(&c.2));
        }
        cards.sort_by_key(|c| pins.iter().position(|p| *p == pin_of(&c.2)).unwrap_or(usize::MAX));
        let app = self.app();
        app.set_library_kind(kind.into());
        app.set_sort(LIBRARY_SORTS[self.library_sort].into());
        app.set_list_title("Library".into());
        app.set_empty_text(match (cards.is_empty(), kind) {
            (false, _) => "",
            (_, "Artists") => "The artists of songs in your library appear here.",
            _ => "Albums of songs in your library appear here. Like a song, sync a Telegram chat or add a folder to begin.",
        }.into());
        app.set_cards(model(cards.into_iter().map(|c| c.2).collect()));
    }

    fn pins(&self) -> Vec<String> {
        self.db.setting("pins").and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
    }

    /// Pins a card to the front of the library, or lets it go back to its place.
    fn pin(&mut self, card: Card) {
        let (mut pins, this) = (self.pins(), pin_of(&card));
        pins.retain(|p| *p != this);
        if !card.pinned {
            pins.insert(0, this);
        }
        _ = self.db.set_setting("pins", &serde_json::to_string(&pins).unwrap_or_default());
        self.show_library();
    }

    pub fn next_library_sort(&mut self) {
        self.library_sort = (self.library_sort + 1) % LIBRARY_SORTS.len();
        _ = self.db.set_setting("library_sort", &self.library_sort.to_string());
        self.show_library();
    }

    /// Goes to a tab of the library. Tabs aren't pages, so Back leaves the library whole.
    pub fn set_library_kind(&mut self, kind: &str) {
        self.library_kind = kind.into();
        _ = self.db.set_setting("library_tab", kind);
        let view = if kind == "Songs" { View::Songs } else { View::Library };
        if self.view == view {
            return self.refresh();
        }
        self.view = view;
        self.show();
    }

    /// Plays what a cover stands for without opening it.
    pub fn play_card(&mut self, card: Card) {
        let local = |c: &Self, f: Filter| c.db.songs(f, Sort::Added).unwrap_or_default();
        let songs = match card.id.as_str() {
            "library-album" => local(self, Filter::Album(&card.params)),
            "library-artist" => local(self, Filter::Artist(&card.params)),
            "library-playlist" => local(self, Filter::Playlist(card.params.parse().unwrap_or(0))),
            "library-liked" => self.liked(Sort::Added).0,
            "library-telegram" => local(self, Filter::Telegram),
            "library-downloads" => local(self, Filter::Downloaded),
            _ if self.offline => return self.toast("Offline Mode is on"),
            id => {
                let (http, id, params) = (self.http.clone(), id.to_owned(), card.params.to_string());
                self.toast(format!("Opening {}", card.title));
                return self.spawn(async move { youtube::page(&http, &id, &params).await }, |c, r| {
                    let songs = r
                        .map(|p| {
                            if p.songs.is_empty() {
                                p.shelves.into_iter().flat_map(|s| s.songs).collect()
                            } else {
                                p.songs
                            }
                        })
                        .unwrap_or_default();
                    let ids: Vec<i64> = c.keep_streams(&songs).iter().map(|s| s.id).collect();
                    if ids.is_empty() { c.toast("Couldn't play this") } else { c.play_list(ids, 0) }
                });
            }
        };
        let ids: Vec<i64> = songs.iter().filter(|s| !self.offline || here(s)).map(|s| s.id).collect();
        if ids.is_empty() { self.toast("No songs to play here") } else { self.play_list(ids, 0) }
    }

    pub fn open_named(&mut self, id: i64, artist: bool) {
        let Some(s) = self.db.song(id) else { return };
        let name = if artist { s.artist } else { s.album };
        self.app().set_player_open(false);
        let filter = if artist { Filter::Artist(&name) } else { Filter::Album(&name) };
        // A single song of the library says little; YouTube has the whole page.
        if self.offline || self.db.songs(filter, Sort::Added).is_ok_and(|v| v.len() > 1) {
            self.open(if artist { View::Artist(name) } else { View::Album(name) });
            return;
        }
        let http = self.http.clone();
        let kind = if artist { youtube::Kind::Artists } else { youtube::Kind::Albums };
        let query = if artist {
            name.clone()
        } else {
            format!("{} {name}", self.db.song(id).map(|s| s.artist).unwrap_or_default())
        };
        self.spawn(async move { youtube::search_cards(&http, &query, kind).await }, move |c, r| {
            match r.ok().and_then(|v| v.into_iter().next()) {
                Some(card) => c.open(View::Page { id: card.id, params: card.params }),
                None => c.toast(format!("Couldn't find {name}")),
            }
        });
    }

    /// One song's row changed: shows it everywhere it's visible.
    pub fn changed(&mut self, id: i64) {
        let song = self.db.song(id);
        if let Some(s) = &song {
            for r in self.all_rows.iter_mut().filter(|r| r.id == id) {
                *r = s.clone();
            }
            let mut fresh = row(s);
            fresh.selected = self.selected.contains(&id);
            let app = self.app();
            let mut models = vec![app.get_songs(), app.get_queue(), app.get_quick()];
            models.extend(app.get_shelves().iter().map(|s| s.songs));
            for m in models {
                for i in 0..m.row_count() {
                    if let Some(old) = m.row_data(i).filter(|r| r.id as i64 == id) {
                        m.set_row_data(
                            i,
                            crate::SongRow { mark: old.mark, hide: old.hide, twin: old.twin, ..fresh.clone() },
                        );
                    }
                }
            }
            if self.current.as_ref().is_some_and(|c| c.id == id) {
                self.app().set_current(fresh);
                self.current = song;
            }
        }
        // Lists that hold only liked or downloaded songs lose the row; others keep their place.
        if matches!(self.view, View::Liked | View::Downloads) && self.filter.is_empty() {
            self.refresh();
        } else {
            self.show_counts();
        }
    }

    pub fn remove(&mut self, id: i64) {
        let Some(song) = self.db.song(id) else { return };
        if self.current.as_ref().is_some_and(|s| s.id == id) {
            self.toast("This song is playing. Play another one first.");
            return;
        }
        // Only the app's own kept copy goes; downloads and the user's files stay on the PC.
        if let Some(p) = song.path.filter(|_| !song.downloaded && song.source != Source::File) {
            _ = std::fs::remove_file(p);
        }
        _ = self.db.remove(id);
        self.toast(format!("Removed {} from your library", song.title));
        self.refresh();
        self.show_queue();
    }

    pub fn add_folder(&mut self) {
        let work = async {
            let folder = rfd::AsyncFileDialog::new().pick_folder().await?;
            let root = folder.path().to_owned();
            tokio::task::spawn_blocking(move || scan(&root)).await.ok()
        };
        self.spawn(work, |c, found| {
            let Some(songs) = found else { return };
            for s in &songs {
                if let Ok(id) = c.db.upsert(Source::File, s, true) {
                    _ = c.db.set_file(id, Some(&s.key), false);
                }
            }
            c.toast(if songs.is_empty() {
                "No songs found in that folder".to_owned()
            } else {
                format!("Added {} songs", songs.len())
            });
            c.refresh();
            c.fill_info();
        });
    }

    /// Finds covers and albums for songs without one, a few a second.
    pub fn fill_info(&mut self) {
        let songs = self.db.needing_info().unwrap_or_default();
        if songs.is_empty() || self.offline {
            return;
        }
        // A new round has the old one's songs too.
        if let Some(old) = self.filling.take() {
            old.abort();
        }
        let http = self.http.clone();
        let round = self.rt.spawn(async move {
            for s in songs {
                // Not answered: left for next time.
                let Ok((art, album)) = art::look_up(&http, &s).await else { break };
                let found = !art.is_empty();
                on_ui(move |c| {
                    _ = c.db.set_info(s.id, &art, &album);
                    if found {
                        c.changed(s.id);
                        if let Some(cur) = c.current.clone().filter(|x| x.id == s.id) {
                            c.load_cover(&cur);
                        }
                    }
                });
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
        self.filling = Some(round.abort_handle());
    }
}

pub fn connect(app: &App) {
    on!(app.on_set_library_view, |c, v| {
        _ = c.db.set_setting("library_view", &v);
        c.app().set_library_view(v)
    });
    on!(app.on_set_library_kind, |c, k| c.set_library_kind(&k));
    on!(app.on_pin, |c, card| c.pin(card));
    on!(app.on_play_card, |c, card| c.play_card(card));
    on!(app.on_open_artist, |c, id| c.open_named(id as i64, true));
    on!(app.on_open_album, |c, id| c.open_named(id as i64, false));
    on!(app.on_remove, |c, id| c.remove(id as i64));
    on!(app.on_add_to_playlist, |c, list, song| {
        for id in c.meant(song) {
            _ = c.db.add_to_playlist(list as i64, id);
        }
        c.toast("Added");
        c.select_none();
        c.refresh()
    });
    on!(app.on_new_playlist, |c, name, song| {
        if let Ok(id) = c.db.create_playlist(name.trim()) {
            for song in c.meant(song) {
                _ = c.db.add_to_playlist(id, song);
            }
            c.select_none();
            c.toast(format!("Created {name}"));
            c.refresh()
        }
    });
    on!(app.on_delete_playlist, |c, id| {
        drop_own_picture(&c.db.playlist_cover(id as i64));
        _ = c.db.delete_playlist(id as i64);
        c.back.retain(|v| *v != View::Playlist(id as i64));
        c.view = View::Songs;
        c.show_counts();
        c.show();
        c.toast("Playlist deleted. Its songs are still in your library.")
    });
    on!(app.on_remove_from_playlist, |c, song| {
        if let View::Playlist(p) = c.view {
            _ = c.db.remove_from_playlist(p, song as i64);
            c.refresh()
        }
    });
    on!(app.on_cover_open, |c| c.cover_open());
    on!(app.on_cover_set, |c, art| c.cover_set(c.app().get_list_playlist() as i64, &art));
    on!(app.on_cover_picture, |c| c.cover_picture(c.app().get_list_playlist() as i64));
    on!(app.on_add_folder, |c| c.add_folder());
}
