//! Moving between pages, and the ones that are lists: songs, search results, YouTube Music's own.
use super::covers::on_disk;
use super::downloads::here;
use super::rows::{card, length_of, model, row};
use super::{Core, View, with};
use crate::{
    App, ListTab, Playlist, Shelf, SongRow, art,
    db::{self, Filter, NewSong, Song, Sort, Source},
    import,
    youtube::{self, Kind},
};

pub const TURNED_AWAY: &str = "YouTube Music is refusing searches from this connection for now. Try again in a while.";

const MOST_SEARCHES: usize = 10;

impl Core {
    /// Goes to a page and remembers the one before it.
    pub fn open(&mut self, view: View) {
        if view != self.view {
            let old = std::mem::replace(&mut self.view, view);
            self.back.push(old);
        }
        self.show();
    }

    pub fn go_back(&mut self) {
        if let Some(v) = self.back.pop() {
            self.view = v;
            self.show();
        }
    }

    /// Fills the window with the current page.
    pub fn show(&mut self) {
        self.visit += 1;
        self.yt_page(None);
        self.filter.clear();
        self.selected.clear();
        let app = self.app();
        app.set_player_open(false);
        app.set_selected_count(0);
        app.set_picking(false);
        app.set_round_art(false);
        app.set_can_go_back(!self.back.is_empty());
        app.set_loading(false);
        app.set_empty_text("".into());
        app.set_list_art("".into());
        app.set_list_subtitle("".into());
        app.set_list_playlist(0);
        app.set_list_tabs(model(vec![]));
        app.set_songs(model(vec![]));
        app.set_cards(model(vec![]));
        let (page, nav) = match &self.view {
            View::Home => ("home", "home"),
            View::Discover => ("discover", "discover"),
            View::Search => ("search", "search"),
            View::Library => ("grid", "library"),
            View::Songs => ("list", "songs"),
            View::Liked => ("list", "liked"),
            View::Telegram => ("list", "telegram"),
            View::Downloads => ("list", "downloads"),
            View::Recent => ("list", "recent"),
            // The library is one page: Songs is the first of its tabs.
            View::Album(_) | View::Artist(_) => ("list", "library"),
            View::Playlist(_) => ("list", "playlist"),
            View::Page { .. } | View::Chat { .. } => ("list", ""),
            View::Settings(_) => ("settings", "settings"),
        };
        app.set_list_is_library(page == "list" && !nav.is_empty());
        app.set_list_length("".into());
        app.set_list_numbered(false);
        app.set_list_covered(false);
        app.set_list_kind("".into());
        self.wear(None);
        app.set_page(page.into());
        app.set_nav(nav.into());
        match self.view.clone() {
            View::Home => self.show_home(),
            View::Search => self.run_search(),
            View::Discover => self.show_discover(),
            View::Library => self.show_library(),
            View::Page { id, params } => self.show_page(id, params),
            View::Settings(section) => self.show_settings(&section),
            View::Chat { id, title } => self.show_chat(id, &title),
            _ => self.show_list(),
        }
    }

    /// Redraws the open library list after something in it changed.
    pub fn refresh(&mut self) {
        self.show_counts();
        match self.view {
            View::Home => self.show_quick(),
            View::Search if self.search_library => self.run_search(),
            View::Discover | View::Search | View::Page { .. } | View::Settings(_) | View::Chat { .. } => {}
            View::Library => self.show_library(),
            _ => self.show_list(),
        }
    }

    pub fn show_counts(&self) {
        let (songs, telegram, downloads) = self.db.counts();
        let app = self.app();
        app.set_count_songs(songs as i32);
        app.set_count_liked(self.liked(Sort::Added).0.len() as i32);
        app.set_count_telegram(telegram as i32);
        app.set_count_downloads(downloads as i32);
        let groups = |column| self.db.groups(column).map_or(0, |g| g.len());
        app.set_count_albums((groups("album") + self.yt_cards("Albums").len()) as i32);
        app.set_count_artists((groups("artist") + self.yt_cards("Artists").len()) as i32);
        let lists = self.db.playlists().unwrap_or_default();
        app.set_count_playlists((3 + lists.len() + self.yt_cards("Playlists").len()) as i32);
        app.set_playlists(model(lists.into_iter().map(|p| Playlist { id: p.0 as i32, name: p.1.into() }).collect()));
    }

    pub fn show_list(&mut self) {
        let lists = self.db.playlists().unwrap_or_default();
        let (title, filter, empty) = match &self.view {
            View::Songs => (
                "Songs".to_owned(),
                Filter::All,
                "Your library is empty. Sync a Telegram chat in Settings, add a folder, or like a song from Search.",
            ),
            View::Liked => ("Liked Songs".into(), Filter::Liked, "Songs you like appear here."),
            View::Telegram => {
                ("Telegram Songs".into(), Filter::Telegram, "Sign in to Telegram in Settings and pick a chat to sync.")
            }
            View::Downloads if self.cached_tab => {
                ("Downloads".into(), Filter::Cached, "Songs you play are kept here, and play without internet.")
            }
            View::Downloads => ("Downloads".into(), Filter::Downloaded, "Songs you download appear here."),
            View::Recent => ("Recently Played".into(), Filter::Recent, "Songs you play appear here."),
            View::Album(a) => (a.clone(), Filter::Album(a), ""),
            View::Artist(a) => (a.clone(), Filter::Artist(a), ""),
            View::Playlist(p) => (
                lists.iter().find(|l| l.0 == *p).map(|l| l.1.clone()).unwrap_or_default(),
                Filter::Playlist(*p),
                "This playlist is empty. Add songs from a song's menu.",
            ),
            _ => return,
        };
        let covered = matches!(self.view, View::Album(_) | View::Artist(_) | View::Playlist(_));
        let songs = self.db.songs(filter, self.sort).unwrap_or_default();
        self.in_both.clear();
        self.all_rows = match self.view {
            View::Liked => self.liked_rows(),
            View::Downloads => {
                let other = if self.cached_tab { Filter::Downloaded } else { Filter::Cached };
                let other = self.db.songs(other, self.sort).map_or(0, |s| s.len());
                let (downloaded, cached) = if self.cached_tab { (other, songs.len()) } else { (songs.len(), other) };
                let on = if self.cached_tab { "Cached" } else { "Downloaded" };
                self.show_tabs(&[("Downloaded", downloaded), ("Cached", cached)], on);
                songs
            }
            _ => songs,
        };
        if self.offline {
            self.all_rows.retain(here);
        }
        let app = self.app();
        app.set_list_title(title.into());
        if let View::Playlist(p) = self.view {
            app.set_list_playlist(p as i32);
        }
        if covered {
            let chosen = match self.view {
                View::Playlist(p) => Some(self.db.playlist_cover(p)).filter(|c| !c.is_empty()),
                _ => None,
            };
            let art = chosen.or_else(|| self.all_rows.iter().find(|s| !s.art.is_empty()).map(|s| s.art.clone()));
            app.set_list_art(art.clone().unwrap_or_default().into());
            app.set_round_art(matches!(self.view, View::Artist(_)));
            app.set_list_covered(true);
            app.set_list_numbered(matches!(self.view, View::Album(_)));
            app.set_list_kind(
                match self.view {
                    View::Album(_) => "Album",
                    View::Artist(_) => "Artist",
                    _ => "Playlist",
                }
                .into(),
            );
            self.tint_page(art.unwrap_or_default());
        }
        let app = self.app();
        let n = self.all_rows.len();
        let by = self
            .all_rows
            .first()
            .filter(|f| matches!(self.view, View::Album(_)) && self.all_rows.iter().all(|s| s.artist == f.artist))
            .map(|s| s.artist.clone());
        app.set_list_subtitle(by.unwrap_or_default().into());
        app.set_empty_text(if n == 0 {
            if self.offline {
                "None of these songs are on this PC. Turn off Offline Mode to see them all."
            } else {
                empty
            }
            .into()
        } else {
            "".into()
        });
        self.show_rows();
    }

    fn show_tabs(&self, tabs: &[(&str, usize)], on: &str) {
        let tabs = tabs.iter().map(|(name, n)| ListTab { name: (*name).into(), count: *n as i32, on: *name == on });
        self.app().set_list_tabs(model(tabs.collect()));
    }

    /// Liked Songs from where the page's tab says. One in both places is under both.
    fn liked_rows(&mut self) -> Vec<Song> {
        self.load_yt_library();
        let (mut songs, mut twins) = self.liked(self.sort);
        // Some are in the library from Telegram, not liked there.
        let (own, known) = (self.own_songs(), self.db.on_youtube());
        let there = songs.iter().filter(|s| s.source == Source::YouTube);
        twins.extend(there.filter(|s| own.copy(s, &known).is_some()).map(|s| s.id));
        let telegram = |s: &Song| s.source != Source::YouTube || twins.contains(&s.id);
        let youtube = |s: &Song| s.source == Source::YouTube || twins.contains(&s.id);
        let count = |from: &dyn Fn(&Song) -> bool| songs.iter().filter(|s| from(s)).count();
        let tabs = [("All", songs.len()), ("Telegram", count(&telegram)), ("YouTube", count(&youtube))];
        if !songs.is_empty() {
            self.show_tabs(&tabs, &self.liked_from);
        }
        match self.liked_from.as_str() {
            "Telegram" => songs.retain(telegram),
            "YouTube" => songs.retain(youtube),
            _ => {}
        }
        self.in_both = twins;
        songs
    }

    fn set_list_tab(&mut self, tab: &str) {
        if self.view == View::Downloads {
            self.cached_tab = tab == "Cached";
        } else {
            self.liked_from = tab.into();
            _ = self.db.set_setting("liked_from", tab);
        }
        self.select_none();
        self.refresh();
    }

    pub fn shown(&self) -> Vec<&Song> {
        let words = db::fold(&self.filter);
        self.all_rows
            .iter()
            .filter(|s| {
                words.is_empty() || {
                    let text = db::fold(&format!("{} {} {}", s.title, s.artist, s.album));
                    words.split_whitespace().all(|w| text.contains(w))
                }
            })
            .collect()
    }

    /// Shows the page's songs that pass the filter.
    pub fn show_rows(&self) {
        let mut rows: Vec<SongRow> = self.shown().into_iter().map(row).collect();
        let had = if matches!(self.view, View::Chat { .. }) { self.db.in_library() } else { Default::default() };
        for r in &mut rows {
            let id = r.id as i64;
            r.selected = self.selected.contains(&id);
            r.twin = self.in_both.contains(&id);
            r.mark = match (had.contains(&id), self.new_in_chat.contains(&id)) {
                (true, _) => "In library",
                (_, true) if matches!(self.view, View::Chat { .. }) => "New",
                _ => "",
            }
            .into();
        }
        self.app().set_songs(model(rows));
        let mut length = length_of(&self.all_rows);
        if self.view == View::Downloads && !length.is_empty() {
            let size = |s: &Song| s.path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
            length += &format!(", {:.0} MB", self.all_rows.iter().map(size).sum::<u64>() as f64 / 1e6);
        }
        self.app().set_list_length(length.into());
    }

    /// Gives songs that aren't in the library a place in the database, so they can be played.
    pub fn keep_streams(&self, songs: &[NewSong]) -> Vec<Song> {
        let ids = self.db.upsert_all(Source::YouTube, songs, false).unwrap_or_default();
        ids.into_iter().filter_map(|id| self.db.song(id)).collect()
    }

    /// Opens one of YouTube Music's own pages: an album, artist, playlist or mood.
    pub fn show_page(&mut self, id: String, params: String) {
        let visit = self.visit;
        self.app().set_list_title("".into());
        if self.offline {
            self.app().set_empty_text("Offline Mode is on.".into());
            return;
        }
        self.app().set_loading(true);
        self.all_rows.clear();
        let http = self.http.clone();
        let page = id.clone();
        self.spawn(async move { youtube::page(&http, &id, &params).await }, move |c, r| {
            if c.visit != visit {
                return;
            }
            c.app().set_loading(false);
            match r {
                Ok(p) => {
                    c.yt_page(Some((&page, &p)));
                    c.all_rows = c.keep_streams(&p.songs);
                    let app = c.app();
                    app.set_list_title(p.title.into());
                    app.set_list_subtitle(p.subtitle.strip_prefix("Playlist • ").unwrap_or(&p.subtitle).into());
                    app.set_list_art(p.art.as_str().into());
                    app.set_empty_text(if p.songs.is_empty() && p.cards.is_empty() {
                        "Nothing to show here.".into()
                    } else {
                        "".into()
                    });
                    app.set_cards(model(p.cards.into_iter().map(card).collect()));
                    app.set_list_covered(!p.songs.is_empty() && !p.art.is_empty());
                    app.set_list_numbered(page.starts_with("MPRE"));
                    app.set_list_kind(
                        match page.get(..2) {
                            Some("MP") => "Album",
                            Some("VL") => "Playlist",
                            Some("UC") => "Artist",
                            _ => "",
                        }
                        .into(),
                    );
                    c.tint_page(p.art);
                    if p.shelves.is_empty() {
                        c.show_rows();
                    } else {
                        // An artist: shelves, like Home.
                        let (shelves, ids) = c.shelve(p.shelves);
                        c.shelves = ids;
                        c.app().set_shelves(model(shelves));
                        c.app().set_round_art(true);
                        c.app().set_page("shelves".into());
                    }
                }
                Err(_) => {
                    c.app().set_empty_text("Couldn't open this page. Check your connection and try again.".into())
                }
            }
        });
    }

    /// Shelves as the window wants them, and the ids of their songs.
    pub fn shelve(&mut self, shelves: Vec<youtube::Shelf>) -> (Vec<Shelf>, Vec<Vec<i64>>) {
        shelves
            .into_iter()
            .map(|s| {
                self.hides.extend(s.hides);
                // Only an account's Home learns from it.
                let hides = |id: &str| crate::account::signed_in() && self.hides.contains_key(id);
                let songs = self.keep_streams(&s.songs);
                // Tiles win where a shelf has both: a row holds one kind.
                let ids = songs.iter().map(|s| s.id).collect();
                let songs = if s.cards.is_empty() {
                    songs.iter().map(|s| SongRow { hide: hides(&s.key), ..row(s) }).collect()
                } else {
                    vec![]
                };
                let cards = s.cards.into_iter().map(|k| crate::Card { hide: hides(&k.id), ..card(k) }).collect();
                (Shelf { title: s.title.into(), songs: model(songs), cards: model(cards) }, ids)
            })
            .unzip()
    }

    /// Opens what a YouTube link pasted into the search stands for.
    fn open_pasted(&mut self, link: import::Pasted) {
        self.app().set_query("".into());
        if self.offline {
            return self.toast("Offline Mode is on");
        }
        let video = match link {
            import::Pasted::Page(id) => return self.open(View::Page { id, params: String::new() }),
            import::Pasted::Video(id) => id,
        };
        self.toast("Opening the link...");
        let http = self.http.clone();
        self.spawn(async move { youtube::song(&http, &video).await }, |c, r| match r {
            Ok(song) => {
                let ids: Vec<i64> = c.keep_streams(&[song]).iter().map(|s| s.id).collect();
                c.play_list(ids, 0)
            }
            Err(_) => c.toast("Couldn't open this link"),
        });
    }

    /// Searches for the typed words, in the library or on YouTube Music.
    pub fn run_search(&mut self) {
        self.visit += 1;
        let visit = self.visit;
        self.all_rows.clear();
        let app = self.app();
        app.set_songs(model(vec![]));
        app.set_cards(model(vec![]));
        app.set_empty_text("".into());
        self.show_recent_searches();
        if self.query.trim().is_empty() {
            return;
        }
        if self.search_library {
            self.all_rows = self.db.songs(Filter::All, self.sort).unwrap_or_default();
            if self.offline {
                self.all_rows.retain(here);
            }
            self.filter = self.query.clone();
            self.show_rows();
            if self.shown().is_empty() {
                self.app().set_empty_text("No songs like that in your library.".into());
            }
            return;
        }
        self.filter.clear();
        if self.offline {
            self.app().set_empty_text("Offline Mode is on. My Library still works.".into());
            return;
        }
        self.app().set_loading(true);
        let (http, query, kind) = (self.http.clone(), self.query.clone(), self.kind);
        let work = async move {
            if kind == Kind::Songs {
                youtube::search_songs(&http, &query).await.map(|s| (s, vec![]))
            } else {
                youtube::search_cards(&http, &query, kind).await.map(|c| (vec![], c))
            }
        };
        self.spawn(work, move |c, r| {
            if c.visit != visit {
                return;
            }
            c.app().set_loading(false);
            match r {
                Ok((songs, cards)) => {
                    c.app().set_empty_text(if songs.is_empty() && cards.is_empty() {
                        "No results.".into()
                    } else {
                        "".into()
                    });
                    c.all_rows = c.keep_streams(&songs);
                    c.app().set_cards(model(cards.into_iter().map(card).collect()));
                    c.show_rows();
                }
                Err(e) if youtube::turned_away(&e) => c.app().set_empty_text(TURNED_AWAY.into()),
                Err(_) => c.app().set_empty_text("Couldn't reach YouTube Music. Check your connection.".into()),
            }
        });
    }

    fn recent_searches(&self) -> Vec<String> {
        self.db.setting("recent_searches").and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
    }

    /// The last searches, newest first, for a search page with nothing typed yet.
    fn show_recent_searches(&self) {
        self.app().set_recent_searches(model(self.recent_searches().into_iter().map(Into::into).collect()));
    }

    /// Puts the words on top of the recent searches, or takes them out. No words at all clears the list.
    fn note_search(&self, words: &str, keep: bool) {
        let words = words.trim();
        let mut list = if words.is_empty() { vec![] } else { self.recent_searches() };
        list.retain(|w| db::fold(w) != db::fold(words));
        if keep {
            list.insert(0, words.to_owned());
            list.truncate(MOST_SEARCHES);
        }
        _ = self.db.set_setting("recent_searches", &serde_json::to_string(&list).unwrap_or_default());
        self.show_recent_searches();
    }

    pub fn show_settings(&mut self, section: &str) {
        let title = match section {
            "telegram" => "Telegram",
            "youtube" => "YouTube Music",
            "import" => "Import Playlists",
            "spotify" => {
                self.load_sp_library();
                "Spotify"
            }
            "addons" => "Addons",
            "appearance" => "Themes",
            "player" => "Player",
            "lyrics" => "Lyrics",
            "equalizer" => "Equalizer",
            "audio" => "Audio",
            "backup" => "Backup",
            "storage" => "Storage",
            "connection" => "Connection",
            "about" => "About",
            _ => "Settings",
        };
        self.app().set_list_title(title.into());
        self.app().set_section(section.into());
        self.show_signal();
        self.show_addons();
        let bytes: u64 = self
            .db
            .cached_files()
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, p)| Some(std::fs::metadata(p).ok()?.len()))
            .sum();
        self.app().set_cache_size(
            if bytes >= 1 << 30 {
                format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
            } else {
                format!("{} MB", bytes >> 20)
            }
            .into(),
        );
        self.app().set_downloads_folder(self.downloads.display().to_string().into());
    }

    /// Washes the page in its cover's colour.
    pub fn tint_page(&self, url: String) {
        if url.is_empty() || (self.offline && !on_disk(&url, &self.data.join("art"))) {
            return;
        }
        let (visit, http, dir) = (self.visit, self.http.clone(), self.data.join("art"));
        self.spawn(async move { art::load(&http, &dir, &url, 64).await }, move |c, r| {
            if let (Ok(p), true) = (r, c.visit == visit) {
                let (r, g, b) = art::tint(&p);
                c.wear(Some((r, g, b)));
            }
        });
    }
}

pub fn connect(app: &App) {
    on!(app.on_go, |c, page| {
        let view = match page.as_str() {
            "discover" => View::Discover,
            "search" => View::Search,
            "library" if c.library_kind == "Songs" => View::Songs,
            "library" => View::Library,
            "songs" => View::Songs,
            "liked" => View::Liked,
            "telegram" => View::Telegram,
            "downloads" => View::Downloads,
            "recent" => View::Recent,
            "home" => View::Home,
            p => match p.strip_prefix("settings") {
                Some(section) => View::Settings(section.trim_start_matches('/').to_owned()),
                None => View::Home,
            },
        };
        c.open(view)
    });
    on!(app.on_set_list_tab, |c, tab| c.set_list_tab(&tab));
    on!(app.on_back, |c| c.go_back());
    on!(app.on_open_card, |c, card| {
        let view = match card.id.as_str() {
            "library-album" => View::Album(card.params.into()),
            "library-artist" => View::Artist(card.params.into()),
            "library-playlist" => View::Playlist(card.params.parse().unwrap_or(0)),
            "library-songs" => View::Songs,
            "library-liked" => View::Liked,
            "library-telegram" => View::Telegram,
            "library-downloads" => View::Downloads,
            "library-recent" => View::Recent,
            id => View::Page { id: id.to_owned(), params: card.params.into() },
        };
        c.open(view)
    });
    on!(app.on_open_playlist, |c, id| c.open(View::Playlist(id as i64)));
    on!(app.on_search, |c, q| {
        if let Some(link) = import::pasted(&q) {
            return c.open_pasted(link);
        }
        c.query = q.into();
        if !c.query.trim().is_empty() {
            c.note_search(&c.query, true);
        }
        c.run_search()
    });
    on!(app.on_forget_search, |c, words| c.note_search(&words, false));
    on!(app.on_set_search_kind, |c, k| {
        c.search_library = k == "My Library";
        c.kind = match k.as_str() {
            "Albums" => Kind::Albums,
            "Artists" => Kind::Artists,
            "Playlists" => Kind::Playlists,
            _ => Kind::Songs,
        };
        c.app().set_search_kind(k);
        c.run_search()
    });
    on!(app.on_filter, |c, t| {
        c.filter = t.into();
        c.show_rows()
    });
    on!(app.on_next_sort, |c| {
        if c.view == View::Library {
            return c.next_library_sort();
        }
        let (sort, name) = match c.sort {
            Sort::Added => (Sort::Title, "Title"),
            Sort::Title => (Sort::Artist, "Artist"),
            Sort::Artist => (Sort::Added, "Date added"),
        };
        c.sort = sort;
        c.app().set_sort(name.into());
        c.show_list()
    });
    on!(app.on_open_mood, |c, m| c.open(View::Page { id: youtube::MOOD_PAGE.into(), params: m.params.into() }));
}
