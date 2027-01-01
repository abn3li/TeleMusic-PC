//! The app's state and the ways to reach it. The interface thread owns everything in `Core`; slow
//! work runs on tokio and comes back through `Core::spawn`. Each file beside this one adds one
//! subject's methods to `Core`, and a `connect` that ties them to the window's buttons.
macro_rules! on {
    // `on!(app.on_name, |core, argument| ...)` runs the code with `Core` when the window calls `name`.
    ($app:ident.$name:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {
        $app.$name(move |$($arg),*| { with(|$c| { $body; }); })
    };
}

mod addon_list;
mod backups;
mod chat_songs;
mod covers;
mod downloads;
mod editing;
mod home;
mod importing;
mod library;
mod likes;
mod now_playing;
mod own;
mod pages;
mod playback;
mod radio;
mod rows;
mod selection;
mod sound;
mod telegram_account;
mod ticking;
mod upgrade;
mod versions;

use crate::{
    App, MainWindow, Shelf, account,
    addons::{self, Addons},
    clips, crash,
    db::{Db, Song, Sort},
    dns, history, lyrics, media_keys,
    player::Player,
    queue::Queue,
    spotify,
    telegram::Telegram,
    themes, updates,
    youtube::{self, AudioLink, Kind},
};
pub use covers::{ART, cover_for};
pub use downloads::sweep_cache;
pub use library::LIBRARY_SORTS;
#[cfg(debug_assertions)]
pub use library::scan;
pub use radio::youtube_key;
pub use rows::{card, model};
use slint::{ComponentHandle, SharedString};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
#[cfg(debug_assertions)]
pub use telegram_account::qr_picture;

#[derive(Clone, Debug, PartialEq)]
pub enum View {
    Home,
    Discover,
    Search,
    Library,
    Songs,
    Liked,
    Telegram,
    Downloads,
    Recent,
    Album(String),
    Artist(String),
    Playlist(i64),
    Page {
        id: String,
        params: String,
    },
    /// The songs of a Telegram chat, to pick from.
    Chat {
        id: i64,
        title: String,
    },
    /// One of its pages, or "" for the first.
    Settings(String),
}

pub struct Core {
    pub ui: MainWindow,
    pub db: Db,
    pub rt: tokio::runtime::Runtime,
    pub http: reqwest::Client,
    pub data: PathBuf,
    pub downloads: PathBuf,
    pub tg: Option<Arc<Telegram>>,
    pub player: Player,
    pub queue: Queue,
    pub current: Option<Song>,
    /// Goes up with every song started, so an answer for an earlier one is dropped.
    pub ticket: u64,
    pub playing: bool,
    /// The song ended or failed: Play starts it again.
    pub idle: bool,
    pub failures: u32,
    pub link_retry: bool,
    /// A Telegram song that wouldn't play, so its YouTube copy does, and what was wrong.
    pub stand_in: Option<(i64, String)>,
    /// Whether to do that.
    pub twins: bool,
    pub resume_at: Duration,
    pub links: HashMap<String, AudioLink>,
    pub addons: Addons,
    /// Swap YouTube songs, and Telegram ones, for a lossless copy an addon has.
    pub better: [bool; 2],
    /// The addon the playing copy came from, and what kind of file it is.
    pub copy: Option<(String, String)>,
    /// A better copy on its way to the song that plays.
    pub upgrade: Option<upgrade::Upgrade>,
    pub ahead: Option<upgrade::Ahead>,
    /// The copy playing was compared by ear, whatever its length.
    pub compared: bool,
    pub addon_found: Option<addons::Addon>,
    pub prefetching: HashSet<String>,
    pub downloading: HashSet<i64>,
    /// Looking for covers that are missing, one round at a time.
    pub filling: Option<tokio::task::AbortHandle>,
    pub lines: Vec<lyrics::Line>,
    pub view: View,
    pub back: Vec<View>,
    /// What tells YouTube an item on Home isn't wanted, by the item's id.
    pub hides: HashMap<String, String>,
    /// What each source gave in Find Lyrics.
    pub lyric_finds: Vec<Option<crate::words::Lyrics>>,
    pub lyric_turn: u64,
    /// Goes up with every page opened, for the same reason as `ticket`.
    pub visit: u64,
    pub sort: Sort,
    pub filter: String,
    pub query: String,
    pub kind: Kind,
    pub all_rows: Vec<Song>,
    /// The shown songs that are on YouTube as well as where they come from.
    pub in_both: HashSet<i64>,
    /// The library's own songs that play where YouTube's were chosen, and those.
    pub instead_of: HashMap<i64, i64>,
    pub shelves: Vec<Vec<i64>>,
    pub home: Vec<Shelf>,
    pub home_ids: Vec<Vec<i64>>,
    pub discover: Vec<Shelf>,
    pub discover_ids: Vec<Vec<i64>>,
    pub quick: Vec<i64>,
    /// The large cards on Home.
    pub picks: Vec<crate::Pick>,
    /// The playlists of each mood opened on Home, by its params.
    pub mood_lists: HashMap<String, Vec<crate::Card>>,
    /// Searching the library, not YouTube.
    pub search_library: bool,
    pub library_kind: String,
    /// Which of Liked Songs show: All, Telegram or YouTube.
    pub liked_from: String,
    /// Downloads shows the songs kept as they played.
    pub cached_tab: bool,
    /// The place in `LIBRARY_SORTS`.
    pub library_sort: usize,
    /// The songs on the player's Similar page.
    pub similar: Vec<i64>,
    pub selected: HashSet<i64>,
    pub edited: i64,
    /// The songs that came to the open chat since it was last opened.
    pub new_in_chat: HashSet<i64>,
    pub likes: likes::State,
    pub sound_on: bool,
    pub gains: [f32; 10],
    pub preset: String,
    pub normalize: bool,
    pub crossfade: u64,
    /// The next start blends in over the song before it, for this long.
    pub handing_over: Option<Duration>,
    /// Songs of one album follow each other without a crossfade.
    pub keep_albums: bool,
    /// A short fade when a song is skipped, too.
    pub fade_skips: bool,
    /// The sound device in use, which has an equalizer of its own.
    pub output: String,
    /// When the place in the song was last written down.
    pub kept_at: std::time::Instant,
    pub looking_at_output: Option<std::time::Instant>,
    pub autoplay: bool,
    /// The song Autoplay last looked for company for.
    pub radio_for: i64,
    pub offline: bool,
    pub cache_limit: u64,
    pub sleep: Option<Sleep>,
    pub muted: Option<f32>,
    pub language: String,
    pub translating: bool,
    pub shift: i64,
    pub qr: u64,
    pub toast: u64,
    pub looks: themes::Looks,
    pub account: account::State,
    pub spotify: spotify::State,
    pub clips: clips::State,
    pub updates: updates::State,
    pub heard: Option<history::Heard>,
    /// The last picture of lyrics, and its song.
    pub share: Option<(image::RgbaImage, String)>,
    #[cfg(windows)]
    pub keys: Option<media_keys::Keys>,
}

#[derive(Clone, Copy)]
pub enum Sleep {
    At(std::time::Instant),
    SongEnd,
}

thread_local! {
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
}

/// Runs `f` with the app's state. Does nothing when `Core` is already in use further up the call.
pub fn with<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    CORE.with(|c| c.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Runs `f` on the interface thread, from any thread.
pub fn on_ui(f: impl FnOnce(&mut Core) + Send + 'static) {
    _ = slint::invoke_from_event_loop(move || _ = with(f));
}

/// Hands the app's state to the interface thread, where `with` finds it.
pub fn begin(core: Core) {
    CORE.with_borrow_mut(|c| *c = Some(core));
}

/// What the window has to look like from its first moment.
pub fn show_choices(app: &App, db: &Db) {
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_library_view(
        db.setting("library_view")
            .filter(|v| ["shelf", "grid", "list"].contains(&v.as_str()))
            .unwrap_or_else(|| "shelf".into())
            .into(),
    );
    app.set_by_word(db.setting("by_word").as_deref() != Some("0"));
    app.set_languages(model(lyrics::LANGUAGES.iter().map(|l| l.1.into()).collect()));
}

impl Core {
    /// Everything at rest: no song, the Home page, and nothing asked of the network yet.
    #[allow(clippy::too_many_arguments)] // each is opened once, in `main`
    pub fn new(
        ui: MainWindow,
        db: Db,
        rt: tokio::runtime::Runtime,
        http: reqwest::Client,
        data: PathBuf,
        downloads: PathBuf,
        player: Player,
        addons: Addons,
        looks: themes::Looks,
    ) -> Core {
        Core {
            ui,
            db,
            rt,
            http,
            downloads,
            data,
            tg: None,
            player,
            queue: Queue::default(),
            current: None,
            ticket: 0,
            playing: false,
            idle: false,
            failures: 0,
            link_retry: false,
            stand_in: None,
            twins: true,
            resume_at: Duration::ZERO,
            links: HashMap::new(),
            addons,
            better: [true; 2],
            copy: None,
            upgrade: None,
            ahead: None,
            compared: false,
            addon_found: None,
            prefetching: HashSet::new(),
            downloading: HashSet::new(),
            filling: None,
            lines: vec![],
            view: View::Home,
            back: vec![],
            hides: HashMap::new(),
            lyric_finds: vec![],
            lyric_turn: 0,
            visit: 0,
            sort: Sort::Added,
            filter: String::new(),
            query: String::new(),
            kind: Kind::Songs,
            all_rows: vec![],
            in_both: HashSet::new(),
            instead_of: HashMap::new(),
            shelves: vec![],
            picks: vec![],
            mood_lists: HashMap::new(),
            home: vec![],
            home_ids: vec![],
            discover: vec![],
            discover_ids: vec![],
            quick: vec![],
            search_library: false,
            library_kind: "All".into(),
            liked_from: "All".into(),
            cached_tab: false,
            library_sort: 0,
            similar: vec![],
            selected: HashSet::new(),
            edited: 0,
            new_in_chat: HashSet::new(),
            likes: Default::default(),
            sound_on: false,
            gains: [0.0; 10],
            preset: "Flat".into(),
            normalize: false,
            crossfade: 0,
            handing_over: None,
            keep_albums: true,
            fade_skips: true,
            output: String::new(),
            kept_at: std::time::Instant::now(),
            looking_at_output: None,
            autoplay: true,
            radio_for: 0,
            offline: false,
            cache_limit: 2,
            sleep: None,
            muted: None,
            language: "ar".into(),
            translating: false,
            shift: 0,
            qr: 0,
            toast: 0,
            looks,
            account: account::State::default(),
            spotify: Default::default(),
            clips: Default::default(),
            updates: Default::default(),
            heard: None,
            share: None,
            #[cfg(windows)]
            keys: None,
        }
    }

    pub fn app(&self) -> App<'_> {
        self.ui.global::<App>()
    }

    /// Runs slow work away from the interface, then `then` with its result back on it.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Core, T) + Send + 'static,
    ) {
        self.rt.spawn(async move {
            let result = work.await;
            on_ui(move |c| then(c, result));
        });
    }

    /// A short message that leaves by itself.
    pub fn toast(&mut self, text: impl Into<SharedString>) {
        self.toast += 1;
        let n = self.toast;
        self.app().set_toast(text.into());
        self.spawn(async { tokio::time::sleep(Duration::from_secs(4)).await }, move |c, _| {
            if c.toast == n {
                c.app().set_toast("".into());
            }
        });
    }

    /// A setting that is on or off.
    pub fn on(&self, key: &str, otherwise: bool) -> bool {
        self.db.setting(key).map_or(otherwise, |v| v == "1")
    }

    /// Remembers a setting that is on or off.
    pub fn keep(&self, key: &str, on: bool) {
        _ = self.db.set_setting(key, if on { "1" } else { "0" });
    }

    /// Reads the user's settings and shows them.
    pub fn load_choices(&mut self) {
        self.player.exact = self.on("bit_perfect", false);
        self.clips.on = self.on("moving_covers", true);
        self.normalize = self.on("normalize", false);
        self.autoplay = self.on("autoplay", true);
        self.offline = self.on("offline", false);
        self.twins = self.on("youtube_copies", true);
        self.translating = self.on("translating", false);
        self.crossfade = self.db.setting("crossfade").and_then(|v| v.parse().ok()).unwrap_or(0).min(12);
        self.keep_albums = self.on("crossfade_keep_albums", true);
        self.fade_skips = self.on("crossfade_skips", true);
        if let Some(folder) = self.db.setting("downloads_folder") {
            self.downloads = folder.into();
        }
        self.liked_from = self.db.setting("liked_from").unwrap_or_else(|| "All".into());
        // With no albums yet, the library opens on its songs.
        self.library_kind = self.db.setting("library_tab").unwrap_or_else(|| {
            if self.db.groups("album").is_ok_and(|g| g.is_empty()) { "Songs" } else { "All" }.into()
        });
        self.library_sort = self
            .db
            .setting("library_sort")
            .and_then(|v| v.parse().ok())
            .filter(|i| *i < LIBRARY_SORTS.len())
            .unwrap_or(0);
        self.cache_limit = self.db.setting("cache_limit").and_then(|v| v.parse().ok()).unwrap_or(2).clamp(1, 100);
        self.language = self
            .db
            .setting("language")
            .filter(|l| lyrics::LANGUAGES.iter().any(|x| x.0 == *l))
            .unwrap_or_else(|| "ar".into());
        self.better = [self.on("better_youtube", true), self.on("better_telegram", true)];
        self.load_sound();
        ART.with_borrow_mut(|a| a.offline = self.offline);
        let app = self.app();
        app.set_normalize(self.normalize);
        app.set_autoplay(self.autoplay);
        app.set_offline(self.offline);
        app.set_translating(self.translating);
        app.set_crossfade(self.crossfade as i32);
        app.set_exact(self.player.exact);
        app.set_moving(self.clips.on);
        youtube::set_quality(&self.db.setting("youtube_quality").unwrap_or_default());
        app.set_yt_quality(youtube::quality().0.into());
        app.set_crossfade_albums(self.keep_albums);
        app.set_crossfade_skips(self.fade_skips);
        app.set_word_motion(self.on("word_motion", true));
        app.set_fade_lines(self.on("fade_lines", false));
        app.set_moving_back(self.on("moving_background", false));
        app.set_dns_names(model(dns::CHOICES.iter().map(|c| c.0).chain([dns::OWN]).map(Into::into).collect()));
        app.set_dns(dns::picked().into());
        app.set_dns_own(self.db.setting("dns_own").unwrap_or_default().into());
        app.set_twins(self.twins);
        self.wear_font(self.on("system_font", false));
        self.show_lyric_sources();
        self.show_backup_place();
        app.set_cache_limit(self.cache_limit as i32);
        app.set_language(self.language_name().into());
    }

    /// Windows's own letters in place of the app's.
    fn wear_font(&self, system: bool) {
        let theme = self.ui.global::<crate::Theme>();
        theme.set_plain(if system { "Segoe UI" } else { "Archivo" }.into());
        theme.set_wide(if system { "Segoe UI" } else { "Archivo Expanded" }.into());
        self.app().set_system_font(system);
    }

    /// What the app says first: that it fell last time, or hello to someone new.
    pub fn greet(&mut self) {
        let app = self.app();
        if let Some(text) = crash::last(&self.data) {
            app.set_crash_text(text.into());
            app.set_dialog("crash".into());
        } else if self.db.setting("welcomed").is_none() {
            _ = self.db.set_setting("welcomed", "1");
            if self.db.counts().0 == 0 {
                app.set_dialog("welcome".into());
            }
        }
    }
}

/// Ties the window's buttons to what they do.
pub fn connect(ui: &MainWindow) {
    let app = &ui.global::<App>();
    addon_list::connect(app);
    backups::connect(app);
    chat_songs::connect(app);
    downloads::connect(app);
    editing::connect(app);
    home::connect(app);
    importing::connect(app);
    library::connect(app);
    likes::connect(app);
    now_playing::connect(app);
    pages::connect(app);
    playback::connect(app);
    radio::connect(app);
    selection::connect(app);
    sound::connect(app);
    telegram_account::connect(app);
    ticking::connect(app);
    on!(app.on_set_moving, |c, v| {
        c.keep("moving_covers", v);
        c.clips.on = v;
        c.app().set_moving(v)
    });
    on!(app.on_set_word_motion, |c, v| {
        c.keep("word_motion", v);
        c.app().set_word_motion(v)
    });
    on!(app.on_set_fade_lines, |c, v| {
        c.keep("fade_lines", v);
        c.app().set_fade_lines(v)
    });
    on!(app.on_set_moving_back, |c, v| {
        c.keep("moving_background", v);
        c.app().set_moving_back(v)
    });
    on!(app.on_set_twins, |c, v| {
        c.keep("youtube_copies", v);
        c.twins = v;
        c.app().set_twins(v)
    });
    on!(app.on_set_system_font, |c, v| {
        c.keep("system_font", v);
        c.wear_font(v)
    });
    on!(app.on_set_dns_own, |c, text| {
        let text = text.trim();
        let good = dns::set_own(text);
        c.app().set_dns_wrong(!good);
        if good {
            _ = c.db.set_setting("dns_own", text);
            c.app().set_dns_own(text.into());
            c.toast("DNS address saved")
        }
    });
    on!(app.on_set_dns, |c, name| {
        dns::pick(&name);
        _ = c.db.set_setting("dns", dns::picked());
        c.app().set_dns(dns::picked().into())
    });
    app.on_open_link(|url| {
        // Only the app's own fixed links come here; anything else would be opened as a program.
        if url.starts_with("https://") {
            _ = std::process::Command::new("explorer").arg(url.as_str()).spawn();
        }
    });
}

/// Closes everything while its threads still run, on a normal exit and on a crash alike. Left to
/// the end of the process, the runtime would wait forever for threads that are already gone.
pub struct Closing;

impl Drop for Closing {
    fn drop(&mut self) {
        let core = CORE.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.take()));
        if let Some(core) = &core {
            core.keep_place();
            core.keep_loudness();
        }
        if let Some(Core { rt, player, tg, .. }) = core {
            drop(player);
            drop(tg);
            rt.shutdown_timeout(Duration::from_millis(500));
        }
    }
}
