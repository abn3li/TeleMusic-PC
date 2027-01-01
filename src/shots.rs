//! Debug builds only: with TELEMUSIC_SHOTS set to a folder, walks through the app by itself,
//! saves a picture of each page and prints what's playing, then quits.
use crate::{
    App, Core, Timer, TimerMode, View,
    db::{Filter, Sort, Source},
    with,
    youtube::Kind,
};
use slint::{ComponentHandle, Model};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Half seconds to wait, the picture to take then (or ""), and what to do next.
type Stop = (u32, &'static str, fn(&mut Core));

fn shoot(dir: &Path, name: &str) {
    let picture = with(|c| c.ui.clone_strong()).and_then(|ui| ui.window().take_snapshot().ok());
    if let Some(p) = picture {
        _ = image::save_buffer(
            dir.join(format!("{name}.png")),
            p.as_bytes(),
            p.width(),
            p.height(),
            image::ColorType::Rgba8,
        );
    }
}

fn section(c: &mut Core, name: &str) {
    c.open(View::Settings(name.into()));
}

fn first_card(c: &mut Core) {
    if let Some(card) = c.app().get_cards().row_data(0) {
        c.open(View::Page { id: card.id.into(), params: card.params.into() });
    }
}

/// The id of a playlist on Home. Tours take their songs from it: one request, where every search
/// counts towards YouTube's limit.
fn a_playlist(c: &Core) -> String {
    c.home
        .iter()
        .flat_map(|s| s.cards.iter().collect::<Vec<_>>())
        .map(|k| k.id.to_string())
        .find(|id| id.starts_with("VL"))
        .unwrap_or_default()
}

fn find(c: &mut Core, kind: Kind, name: &str) {
    c.open(View::Search);
    c.kind = kind;
    c.query = std::env::var("TELEMUSIC_QUERY").unwrap_or("Joji".into());
    c.app().set_query(c.query.as_str().into());
    c.app().set_search_kind(name.into());
    c.run_search();
}

fn now(c: &Core, what: &str) {
    let a = c.app();
    println!(
        "{what}: {:?} at {} playing={} idle={} queue={} sleep={:?} toast={:?}",
        a.get_current().title.as_str(),
        a.get_time_now(),
        a.get_playing(),
        c.idle,
        a.get_queue().row_count(),
        a.get_sleep_text().as_str(),
        a.get_toast().as_str()
    );
}

fn timed(c: &mut Core, at: usize) {
    let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
    let from = std::time::Instant::now();
    c.play_list(ids, at);
    watch(from, "clicked");
}

fn watch(from: std::time::Instant, what: &'static str) {
    Timer::single_shot(Duration::from_millis(10), move || {
        let sounding = with(|c| c.player.poll().position > Duration::ZERO).unwrap_or(true);
        if sounding { println!("{what}: sound after {} ms", from.elapsed().as_millis()) } else { watch(from, what) }
    });
}

fn stops(tour: &str) -> Vec<Stop> {
    match tour {
        "pages" => vec![
            (0, "", |c| {
                if std::env::var("TELEMUSIC_LIGHT").is_ok() {
                    c.pick_theme("latte");
                }
            }),
            (13, "home", |c| c.open(View::Discover)),
            (12, "discover", |c| {
                let mood = c.app().get_moods().row_data(3);
                if let Some(m) = mood {
                    c.open(View::Page { id: crate::youtube::MOOD_PAGE.into(), params: m.params.into() });
                }
            }),
            (9, "mood", |c| find(c, Kind::Artists, "Artists")),
            (7, "artists", first_card),
            (10, "artist", |c| {
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (14, "found", |c| {
                let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
                let list = c.db.create_playlist("Evening").unwrap();
                for id in ids.iter().take(6) {
                    _ = c.db.set_liked(*id, true);
                    _ = c.db.played(*id);
                    _ = c.db.add_to_playlist(list, *id);
                }
                c.show_counts();
                c.open(View::Library);
            }),
            (4, "library", |c| c.open(View::Liked)),
            (3, "", |c| {
                let ids: Vec<i64> = c.shown().iter().take(3).map(|s| s.id).collect();
                for id in ids {
                    c.select(id);
                }
            }),
            (2, "selected", |c| {
                c.select_none();
                c.edit_open(c.all_rows[0].id);
                let words = format!("{} {}", c.all_rows[0].artist, c.all_rows[0].title);
                c.edit_find(words);
            }),
            (9, "edit", |c| c.info_open(c.all_rows[0].id)),
            (2, "info", |c| {
                c.app().set_dialog("playlist".into());
            }),
            (2, "new-playlist", |c| {
                c.app().set_dialog("".into());
                section(c, "")
            }),
            (2, "settings", |c| section(c, "telegram")),
            (2, "telegram", |c| {
                c.app().set_tg_qr(crate::app::qr_picture("tg://login?token=only-a-picture").unwrap());
                c.tg_state("qr")
            }),
            (2, "telegram-qr", |c| section(c, "import")),
            (2, "import", |c| section(c, "appearance")),
            (2, "appearance", |c| section(c, "player")),
            (2, "player-style", |c| section(c, "lyrics")),
            (2, "lyrics-settings", |c| section(c, "equalizer")),
            (2, "equalizer", |c| section(c, "audio")),
            (2, "audio", |c| section(c, "backup")),
            (2, "backup", |c| section(c, "storage")),
            (2, "storage", |c| section(c, "about")),
            (2, "about", |c| c.open(View::Home)),
            (3, "home-again", |_| ()),
        ],
        "sound" => vec![
            (18, "", |c| {
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (14, "", |c| {
                c.player.set_volume(0.0);
                for (k, v) in [
                    ("crossfade", "5"),
                    ("normalize", "1"),
                    ("eq_on", "1"),
                    ("eq_preset", "Bass"),
                    ("translating", "1"),
                ] {
                    _ = c.db.set_setting(k, v);
                }
                c.load_choices();
                let ids: Vec<i64> = c.shown().iter().map(|s| s.id).take(2).collect();
                c.play_list(ids, 0);
                c.set_sleep(30);
            }),
            (22, "bar", |c| {
                now(c, "playing");
                c.app().set_player_open(true);
            }),
            (2, "translated", |c| {
                let a = c.app();
                let other = a.get_lyrics().iter().filter(|l| !l.other.is_empty()).count();
                println!(
                    "lyrics: {} lines, {other} translated, note {:?}",
                    a.get_lyrics().row_count(),
                    a.get_translate_note().as_str()
                );
                a.set_player_open(false);
                section(c, "audio");
                let end = Duration::from_secs(c.current.as_ref().map_or(0, |s| s.duration as u64));
                println!("length {end:?}");
                c.seek_to(end.saturating_sub(Duration::from_secs(9)));
            }),
            (6, "", |c| now(c, "3 s after a seek to 9 s before the end")),
            (8, "signal", |c| {
                now(c, "4 s later, blended into the next");
                println!(
                    "loudness known: {}",
                    c.queue.saved().0.iter().filter(|i| c.db.loudness(**i).is_some()).count()
                );
            }),
            (6, "", |c| {
                now(c, "autoplay added similar songs");
                let list = a_playlist(c);
                println!("importing {list:?}");
                c.import_link(format!("https://music.youtube.com/playlist?list={}", list.trim_start_matches("VL")));
                section(c, "import");
            }),
            (38, "importing", |c| {
                println!("import: {}", c.app().get_import_text());
                let file = c.data.join("backup.zip");
                println!("backup: {:?}", crate::backup::save(&c.db, &file).map_err(|e| e.to_string()));
                println!(
                    "restore: {:?}",
                    crate::backup::restore(&c.db, &file)
                        .map(|r| (r.songs, r.playlists, r.skipped))
                        .map_err(|e| e.to_string())
                );
                c.set_playing(false);
                c.set_offline(true);
                c.open(View::Library);
            }),
            (3, "offline", |c| {
                now(c, "leaving");
                println!("loudness: {:?}", c.player.loudness());
            }),
        ],
        // Themes on real pages, with a song playing.
        "themes" => vec![
            (16, "", |c| {
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (12, "", |c| {
                c.player.set_volume(0.0);
                let ids = c.shown().iter().map(|s| s.id).collect();
                c.play_list(ids, 0);
            }),
            (14, "page", |c| c.open(View::Home)),
            (4, "home-mocha", |c| c.pick_theme("gruvbox")),
            (2, "home-gruvbox", |c| c.pick_theme("nord")),
            (2, "home-nord", |c| {
                c.app().set_win_hover(2);
                section(c, "appearance")
            }),
            (2, "themes-nord", |c| c.pick_theme("latte")),
            (2, "themes-latte", |c| {
                c.app().set_win_hover(3);
                section(c, "")
            }),
            (2, "settings-latte", |c| c.pick_theme("cover")),
            (2, "settings-cover", |c| c.app().set_player_open(true)),
            (3, "player-cover", |c| {
                c.app().set_player_open(false);
                c.theme_add(include_str!("../assets/test/onedark.yaml"));
                println!("base16: {:?}", c.app().get_theme_text().as_str());
                c.theme_add("TM1-1b1030-ffb347-0");
                println!("code: {:?}, {} themes", c.app().get_theme_text().as_str(), c.app().get_themes().row_count());
                section(c, "appearance");
            }),
            (2, "themes-own", |c| c.ui.window().set_size(slint::LogicalSize::new(1240.0, 1900.0))),
            (3, "themes-tall", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(1240.0, 800.0));
                c.open(View::Songs);
                // As a click would: from outside Core.
                let ui = c.ui.clone_strong();
                Timer::single_shot(Duration::ZERO, move || {
                    let a = ui.global::<App>();
                    a.invoke_theme_remove(a.get_theme());
                    a.invoke_set_accent(2);
                    a.invoke_set_corner(14);
                    a.invoke_set_follow_windows(true);
                });
            }),
            (3, "songs-empty", |c| {
                let (a, t) = (c.app(), c.ui.global::<crate::Theme>());
                println!(
                    "removed: {} themes, {:?} accent {} corners {} follow {} dark {}, saved {:?} {:?}",
                    a.get_themes().row_count(),
                    a.get_theme().as_str(),
                    a.get_accent_at(),
                    t.get_corner(),
                    a.get_follow_windows(),
                    t.get_dark(),
                    c.db.setting("theme"),
                    c.db.setting("accents")
                );
                c.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
                c.open(View::Home)
            }),
            (3, "small-home", |c| {
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (8, "small-page", |c| c.app().set_player_open(true)),
            (3, "small-player", |_| ()),
        ],
        // The design over the library in TELEMUSIC_DATA.
        "polish" => vec![
            (1, "", |c| {
                if let Ok(t) = std::env::var("TELEMUSIC_THEME") {
                    c.pick_theme(&t);
                }
                c.player.set_volume(0.0);
                let ids: Vec<i64> =
                    c.db.songs(crate::db::Filter::All, crate::db::Sort::Added).unwrap().iter().map(|s| s.id).collect();
                c.play_list(ids, 0);
            }),
            (16, "", |c| {
                if let Ok(name) = std::env::var("TELEMUSIC_COVER") {
                    let songs = c.db.songs(Filter::All, Sort::Added).unwrap();
                    let art = songs.iter().find(|s| s.title.starts_with(&name)).unwrap().art.clone();
                    c.db.set_playlist_cover(1, &art).unwrap();
                }
                // YouTube gives songs only to an account; the library's stand in for them.
                let songs = c.db.songs(Filter::All, Sort::Added).unwrap().into_iter().take(24);
                let songs = songs.map(|s| crate::db::NewSong {
                    key: s.key,
                    title: s.title,
                    artist: s.artist,
                    album: s.album,
                    duration: s.duration,
                    art: s.art,
                    ..Default::default()
                });
                let http = c.http.clone();
                let mixes =
                    crate::youtube::Shelf { title: "Song mixes".into(), songs: songs.collect(), ..Default::default() };
                c.spawn(async move { crate::youtube::home(&http).await }, move |c, r| {
                    let mut all = vec![mixes];
                    all.extend(r.unwrap_or_default());
                    if std::env::var("TELEMUSIC_THEME").as_deref() != Ok("latte") {
                        c.take_home(all);
                        c.show_feed();
                    }
                });
                c.open(View::Home)
            }),
            (5, "p-home", |c| c.ui.window().set_size(slint::LogicalSize::new(1280.0, 2300.0))),
            (4, "p-home-long", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(1280.0, 820.0));
                if let Some(m) = c.app().get_moods().row_data(5) {
                    c.pick_mood(m);
                }
            }),
            (5, "p-mood", |c| {
                c.pick_mood(c.app().get_mood());
                c.open(View::Playlist(1))
            }),
            (5, "p-playlist", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
                c.open(View::Home)
            }),
            (4, "p-small-home", |c| c.open(View::Playlist(1))),
            (4, "p-small-playlist", |_| ()),
        ],
        // Songs the library has a copy of: it plays, and both marks show.
        "own" => vec![
            (1, "", |c| {
                c.player.set_volume(0.0);
                c.open(View::Liked)
            }),
            (3, "own-liked", |c| {
                let songs = c.db.songs(Filter::Liked, Sort::Added).unwrap();
                let chosen =
                    songs.iter().find(|s| s.source == crate::db::Source::YouTube && s.title == "Glimpse of Us");
                println!("chose {:?}", chosen.map(|s| (s.id, s.source)));
                c.play_list(vec![chosen.unwrap().id], 0);
                println!("plays {:?}", c.current.as_ref().map(|s| (s.id, s.source)));
            }),
            (4, "own-plays", |c| call(c, |a| a.invoke_set_list_tab("Telegram".into()))),
            (2, "own-telegram", |_| {}),
        ],
        "design" => vec![
            (1, "", |c| {
                if let Ok(t) = std::env::var("TELEMUSIC_THEME") {
                    c.pick_theme(&t);
                }
                c.player.set_volume(0.0);
                let ids: Vec<i64> =
                    c.db.songs(crate::db::Filter::All, crate::db::Sort::Added).unwrap().iter().map(|s| s.id).collect();
                c.play_list(ids, 0);
            }),
            (18, "home", |c| c.app().set_player_open(true)),
            (3, "player", |c| c.app().set_side_panel("queue".into())),
            (2, "player-queue", |c| {
                c.app().set_side_panel("similar".into());
                c.side_open()
            }),
            (6, "player-similar", |c| {
                c.app().set_side_panel("info".into());
                c.side_open()
            }),
            (2, "player-info", |c| {
                c.app().set_side_panel("lyrics".into());
                c.app().set_vinyl(true);
            }),
            (2, "player-vinyl", |c| {
                c.app().set_vinyl(false);
                c.library_kind = "All".into();
                c.app().set_library_view("shelf".into());
                c.open(View::Library);
            }),
            (4, "library-all-shelf", |c| c.app().set_library_view("grid".into())),
            (4, "library-all", |c| c.app().set_library_view("list".into())),
            (2, "library-all-list", |c| {
                c.app().set_library_view("shelf".into());
                c.cached_tab = false;
                c.open(View::Downloads);
            }),
            (2, "downloads", |c| {
                c.cached_tab = true;
                c.show();
            }),
            (2, "downloads-cached", |c| {
                c.library_kind = "Albums".into();
                c.open(View::Library);
            }),
            (6, "library-shelf", |c| c.app().set_library_view("grid".into())),
            (3, "library-grid", |c| c.app().set_library_view("list".into())),
            (2, "library-list", |c| {
                c.library_kind = "Playlists".into();
                c.app().set_library_view("shelf".into());
                c.show_library()
            }),
            (3, "library-playlists", |c| {
                c.library_kind = "Artists".into();
                c.show_library()
            }),
            (5, "library-artists", |c| c.open(View::Songs)),
            (3, "library-songs", |c| {
                // As if the account liked some of them.
                let songs = c.db.songs(Filter::All, Sort::Added).unwrap();
                let some: Vec<i64> =
                    songs.iter().filter(|s| s.source == crate::db::Source::YouTube).map(|s| s.id).collect();
                _ = c.db.set_account_likes(&some[some.len() / 2..]);
                c.open(View::Liked)
            }),
            (2, "liked", |c| {
                let ids: Vec<i64> = c.shown().iter().take(2).map(|s| s.id).collect();
                ids.into_iter().for_each(|id| c.select(id));
            }),
            (1, "selected", |c| c.open(View::Playlist(1))),
            (4, "playlist", |c| {
                let most = c.db.groups("album").unwrap().into_iter().max_by_key(|g| g.1);
                c.open(View::Album(most.unwrap().0))
            }),
            (4, "album-library", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(820.0, 560.0));
                c.open(View::Home)
            }),
            (3, "small-home", |c| c.open(View::Playlist(1))),
            (4, "small-playlist", |c| {
                c.library_kind = "Albums".into();
                c.open(View::Library)
            }),
            (4, "small-library", |c| c.app().set_player_open(true)),
            (3, "small-player", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(1900.0, 1000.0));
                c.open(View::Home)
            }),
            (4, "large-home", |c| c.open(View::Library)),
            (4, "large-library", |c| c.app().set_player_open(true)),
            (3, "large-player", |_| ()),
        ],
        // The library's shelf, the album pulled out of it and the player, for a poster.
        "teaser" => vec![
            (1, "", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
                c.player.set_volume(0.0);
                if let Ok(t) = std::env::var("TELEMUSIC_THEME") {
                    c.pick_theme(&t);
                }
                c.library_kind = "Albums".into();
                let songs = c.db.songs(crate::db::Filter::Album("Brand New Day"), crate::db::Sort::Added).unwrap();
                c.play_list(songs.iter().map(|s| s.id).collect(), 0);
                c.open(View::Library);
            }),
            (4, "", |c| c.seek_to(Duration::from_secs(97))),
            (4, "shelf", |c| c.open(View::Album("Brand New Day".into()))),
            (4, "album", |c| c.open(View::Home)),
            (3, "home", |_| ()),
        ],
        "design-web" => vec![
            (0, "", |c| {
                if let Ok(t) = std::env::var("TELEMUSIC_THEME") {
                    c.pick_theme(&t)
                }
            }),
            (12, "first-home", |c| {
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (10, "page-list", |c| find(c, Kind::Albums, "Albums")),
            (6, "search-albums", first_card),
            (8, "album", |c| find(c, Kind::Artists, "Artists")),
            (6, "", first_card),
            (8, "artist", |c| find(c, Kind::Songs, "Songs")),
            (6, "search-songs", |c| c.open(View::Discover)),
            (7, "discover", |c| section(c, "")),
            (2, "settings", |c| section(c, "appearance")),
            (2, "themes", |_| ()),
        ],
        // Needs a trial addon at TELEMUSIC_ADDON: right for the first song, too short for the second.
        // With a stand-in for YouTube Music at TELEMUSIC_YOUTUBE.
        "spotify" => vec![
            (4, "", |c| section(c, "spotify")),
            (2, "sp-out", |c| c.sp_sign_in("abc".into())),
            (1, "sp-wrong", |c| c.sp_sign_in("0123456789abcdef0123456789abcdef".into())),
            (6, "sp-in", |c| {
                println!(
                    "state {:?} as {:?}, error {:?}, lists {:?}",
                    c.app().get_sp_state().as_str(),
                    c.app().get_sp_name().as_str(),
                    c.app().get_sp_error().as_str(),
                    c.app().get_sp_playlists().iter().map(|p| format!("{} {}", p.name, p.count)).collect::<Vec<_>>()
                );
                c.sp_import(1);
            }),
            (16, "", |c| c.sp_import(2)),
            (12, "sp-imported", |c| {
                println!("import: {:?}, lists {:?}", c.app().get_import_text().as_str(), c.db.playlists().unwrap());
                c.sp_sign_out();
                println!("out: {:?}, file {}", c.app().get_sp_state().as_str(), c.data.join("spotify.bin").exists());
            }),
        ],
        // Songs from TELEMUSIC_FILES, with a moving cover, straight to the sound device.
        "straight" => vec![
            (4, "", |c| {
                let songs = crate::app::scan(Path::new(&std::env::var("TELEMUSIC_FILES").unwrap()));
                let ids = c.db.upsert_all(crate::db::Source::File, &songs, true).unwrap();
                for (id, s) in ids.iter().zip(&songs) {
                    c.db.set_file(*id, Some(&s.key), false).unwrap();
                }
                c.player.set_volume(1.0);
                c.app().set_volume(1.0);
                c.play_list(ids, 0);
                c.app().set_player_open(true);
            }),
            (24, "moving", |c| {
                now(c, "mixed");
                let ui = c.ui.clone_strong();
                Timer::single_shot(Duration::ZERO, move || ui.global::<App>().invoke_set_exact(true));
            }),
            (3, "moving-2", |c| {
                now(c, "straight");
                c.app().set_player_open(false);
                section(c, "audio");
            }),
            (3, "straight", |c| {
                println!(
                    "exact {}, clip {}, {:?}",
                    c.player.is_exact(),
                    c.app().get_clip().size().width,
                    c.app().get_signal().iter().map(|f| f.value.to_string()).collect::<Vec<_>>()
                );
                c.next()
            }),
            (6, "not-straight", |c| {
                now(c, "the next, at 44.1");
                println!(
                    "exact {}, {:?}",
                    c.player.is_exact(),
                    c.app().get_signal().iter().map(|f| f.value.to_string()).collect::<Vec<_>>()
                );
                c.set_playing(false);
                c.app().set_chats(crate::model(
                    [("1", "Saved Messages", "Saved"), ("2", "A friend", "Chat"), ("3", "My music", "Channel")]
                        .map(|x| crate::Chat { id: x.0.into(), title: x.1.into(), kind: x.2.into() })
                        .to_vec(),
                ));
                c.tg_state("ready");
                c.app().set_tg_backups(crate::model(
                    [("2026-12-30 09:05", "1:2"), ("2026-12-28 22:41", "1:1")]
                        .map(|x| crate::Fact { name: x.0.into(), value: x.1.into() })
                        .to_vec(),
                ));
                section(c, "backup");
            }),
            (2, "backup-tg", |c| section(c, "telegram")),
            (2, "telegram-proxy", |c| section(c, "player")),
            (2, "moving-setting", |_| ()),
        ],
        // How long each song takes from the click to its sound.
        "quick" => vec![
            (2, "", |c| find(c, Kind::Songs, "Songs")),
            (6, "", |c| {
                c.player.set_volume(0.0);
                timed(c, 0);
            }),
            (12, "", |c| timed(c, 5)),
            (12, "", |c| timed(c, 9)),
            (12, "", |c| {
                // Left to sound a little, so the next one is ready.
                let from = std::time::Instant::now();
                c.next();
                watch(from, "next in the queue");
            }),
            (8, "", |c| now(c, "end")),
        ],
        "lyrics" => vec![
            (6, "", |c| find(c, Kind::Songs, "Songs")),
            (8, "", |c| {
                c.player.set_volume(0.0);
                let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
                c.play_list(ids, 0);
                c.app().set_player_open(true);
                c.app().set_side_panel("lyrics".into());
            }),
            (34, "", |c| {
                now(c, "playing");
                println!(
                    "lines {}, with words {}",
                    c.lines.len(),
                    c.lines.iter().filter(|l| !l.words.is_empty()).count()
                );
                c.seek_to(Duration::from_secs(62));
            }),
            (6, "words", |_| {}),
            (1, "words-2", |c| {
                c.share_mode(true);
                let at = c.lines.iter().position(|l| l.at > Some(60_000)).unwrap_or(0);
                for i in at..at + 3 {
                    c.share_pick(i);
                }
            }),
            (2, "share-pick", |c| c.share_make()),
            (8, "share-card", |c| {
                println!("picture: {:?}", c.app().get_share_picture().size());
                c.app().set_dialog("".into());
                let song = c.current.clone().unwrap();
                c.load_lyrics(&song, true);
            }),
            (16, "", |c| println!("again: {} lines, looking {}", c.lines.len(), c.app().get_lyrics_looking())),
        ],
        // The closed player stays out of sight while the window grows.
        "resize" => vec![
            (8, "", |c| c.ui.window().set_size(slint::LogicalSize::new(1000.0, 560.0))),
            (3, "small", |c| {
                c.ui.window().set_size(slint::LogicalSize::new(1000.0, 860.0));
                for (ms, name) in [(30, "grown-30"), (100, "grown-100"), (200, "grown-200")] {
                    let dir = PathBuf::from(std::env::var_os("TELEMUSIC_SHOTS").unwrap());
                    Timer::single_shot(Duration::from_millis(ms), move || shoot(&dir, name));
                }
            }),
            (3, "", |c| c.app().set_player_open(true)),
            (3, "opened", |c| c.app().set_player_open(false)),
            (3, "closed", |_| {}),
        ],
        "beta2" => vec![
            (13, "", |c| {
                c.player.set_volume(0.0);
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (14, "", |c| {
                let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
                let list = c.db.create_playlist("Evening").unwrap();
                for id in ids.iter().take(9) {
                    _ = c.db.add_to_playlist(list, *id);
                }
                // The same recordings as Telegram would have them, while Telegram isn't signed in.
                for (i, id) in ids.iter().take(2).enumerate() {
                    let s = c.db.song(*id).unwrap();
                    let new = crate::db::NewSong {
                        key: format!("7:{i}"),
                        title: s.title,
                        artist: s.artist,
                        duration: s.duration,
                        ..Default::default()
                    };
                    let song = c.db.upsert(Source::Telegram, &new, true).unwrap();
                    _ = c.db.add_to_playlist(list, song);
                }
                c.open(View::Playlist(list));
            }),
            (4, "b2-playlist", |c| call(c, |a| a.invoke_cover_open())),
            (4, "b2-cover", |c| {
                let arts: Vec<_> = c.app().get_edit_choices().iter().collect();
                println!("{} covers, now {}", arts.len(), c.app().get_list_art());
                let last = arts.last().unwrap().clone();
                println!("chose {last}");
                call(c, move |a| a.invoke_cover_set(last));
            }),
            (4, "b2-covered", |c| {
                println!("cover {}, dialog {:?}", c.app().get_list_art(), c.app().get_dialog().as_str());
                c.app().invoke_set_library_kind("Playlists".into());
                c.open(View::Library)
            }),
            (4, "b2-library", |c| {
                let songs: Vec<i64> = c.db.songs(Filter::Telegram, Sort::Added).unwrap().iter().map(|s| s.id).collect();
                c.play_list(songs, 0);
                c.app().set_player_open(true);
            }),
            (24, "b2-twin", |c| {
                now(c, "twin");
                c.show_signal();
                println!("source: {:?}", c.app().get_signal().row_data(0).map(|f| f.value));
                println!(
                    "kept: {:?}, known: {:?}",
                    c.current.as_ref().unwrap().path,
                    c.on_youtube(c.current.as_ref().unwrap().id)
                );
                call(c, |a| a.invoke_lyrics_find_open());
            }),
            (18, "b2-lyrics", |c| {
                for f in c.app().get_lyric_finds().iter() {
                    println!("{}: {}", f.name, f.note);
                }
                let at = c.app().get_lyric_finds().iter().position(|f| f.on).unwrap_or(0) as i32;
                call(c, move |a| a.invoke_lyrics_take(at));
            }),
            (2, "b2-taken", |c| {
                println!("{} lines", c.lines.len());
                c.app().set_player_open(false);
                section(c, "lyrics")
            }),
            (2, "b2-set-lyrics", |c| {
                call(c, |a| a.invoke_set_lyric_source("LRCLIB".into(), false));
                section(c, "connection")
            }),
            (2, "", |c| {
                println!("off: {:?}", c.db.setting("lyrics_off"));
                call(c, |a| {
                    a.invoke_set_dns("Custom".into());
                    a.invoke_set_dns_own("nonsense".into())
                })
            }),
            (2, "b2-dns-wrong", |c| call(c, |a| a.invoke_set_dns_own("https://dns.quad9.net/dns-query".into()))),
            (2, "b2-dns", |c| {
                c.open(View::Search);
                call(c, |a| a.invoke_search("https://youtu.be/dQw4w9WgXcQ".into()))
            }),
            (16, "b2-pasted", |c| {
                now(c, "pasted");
                section(c, "appearance");
                call(c, |a| a.invoke_set_system_font(true))
            }),
            (3, "b2-font", |c| {
                call(c, |a| a.invoke_set_system_font(false));
                section(c, "player")
            }),
            (2, "b2-player", |c| {
                call(c, |a| {
                    a.invoke_search("https://music.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI".into())
                })
            }),
            (10, "b2-list", |c| println!("list: {:?}, {} songs", c.app().get_list_title().as_str(), c.shown().len())),
        ],
        "beta2-account" => vec![
            (6, "", |c| {
                c.player.set_volume(0.0);
                let new = |k: &str| crate::db::NewSong {
                    key: k.into(),
                    title: k.into(),
                    artist: "A".into(),
                    ..Default::default()
                };
                for k in ["old1", "old2", "old3", "old4", "old5"] {
                    let id = c.db.upsert(Source::YouTube, &new(k), true).unwrap();
                    _ = c.db.set_liked(id, true);
                }
                c.yt_enter(crate::account::Session {
                    cookies: "SID=x; SAPISID=mock".into(),
                    visitor: "Cgmock".into(),
                    ..Default::default()
                })
            }),
            (6, "", |c| section(c, "youtube")),
            (3, "b2-yt", |c| call(c, |a| a.invoke_ask_old_likes())),
            (2, "b2-old-likes", |c| call(c, |a| a.invoke_send_old_likes())),
            (12, "", |c| {
                println!("waiting: {:?}", c.db.setting("youtube_waiting"));
                call(c, |a| {
                    a.invoke_set_yt_privacy("UNLISTED".into());
                    a.invoke_yt_new_playlist("Shared".into(), 0)
                })
            }),
            (4, "b2-yt-new", |c| {
                now(c, "playlist");
                c.open(View::Home)
            }),
            (6, "b2-home", |c| {
                let shelves = c.app().get_shelves();
                let song = shelves.iter().flat_map(|s| s.songs.iter().collect::<Vec<_>>()).find(|s| s.hide);
                let card = shelves.iter().flat_map(|s| s.cards.iter().collect::<Vec<_>>()).find(|s| s.hide);
                println!("can hide: {:?}, {:?}", song.as_ref().map(|s| &s.title), card.as_ref().map(|s| &s.title));
                call(c, move |a| {
                    if let Some(s) = song {
                        a.invoke_hide_song(s.id)
                    }
                    if let Some(k) = card {
                        a.invoke_hide_card(k)
                    }
                });
            }),
            (4, "b2-home-less", |c| now(c, "hidden")),
        ],
        // Long enough for the stand-in to take back cookies nobody changed. Run again, it starts signed in.
        "account-stays" => {
            let look = |c: &mut Core| {
                println!("state {:?}, error {:?}", c.app().get_yt_state().as_str(), c.app().get_yt_error().as_str());
                // Has it asked whose the session is.
                crate::account::ended()
            };
            vec![
                (3, "", |c| {
                    if std::env::var("TELEMUSIC_KEPT").is_err() {
                        c.yt_enter(crate::account::Session {
                            cookies: "SID=x; SAPISID=mock; __Secure-1PSIDTS=0".into(),
                            visitor: "Cgmock".into(),
                            ..Default::default()
                        })
                    }
                }),
                (3, "", look),
                (5, "", look),
                (5, "", look),
                (5, "", look),
                (5, "", look),
                (5, "", look),
                (5, "", look),
            ]
        }
        "account" => vec![
            (6, "", |c| {
                c.pick_theme(if std::env::var("TELEMUSIC_LIGHT").is_ok() { "latte" } else { "mocha" });
                section(c, "youtube")
            }),
            (3, "yt-out", |c| {
                c.yt_enter(crate::account::Session { cookies: "SID=x; SAPISID=wrong".into(), ..Default::default() })
            }),
            (4, "yt-refused", |c| {
                c.yt_enter(crate::account::Session {
                    cookies: "SID=x; SAPISID=mock".into(),
                    visitor: "Cgmock".into(),
                    ..Default::default()
                })
            }),
            (6, "yt-in", |c| {
                println!(
                    "state {:?} as {:?}, file {}",
                    c.app().get_yt_state().as_str(),
                    c.app().get_yt_name().as_str(),
                    c.data.join("youtube.bin").exists()
                );
                section(c, "")
            }),
            (3, "yt-settings", |c| c.open(View::Home)),
            (6, "yt-home", |c| {
                println!("home: {:?}", c.home.iter().map(|s| s.title.to_string()).collect::<Vec<_>>());
                c.open(View::Library)
            }),
            (6, "yt-library", |c| {
                println!(
                    "playlists: {:?}",
                    c.account.library.playlists.iter().map(|p| (&p.id, &p.title)).collect::<Vec<_>>()
                );
                c.open(View::Page { id: "VLLM".into(), params: String::new() })
            }),
            (6, "yt-liked", |c| {
                let ids: Vec<i64> = c.shown().iter().map(|s| s.id).collect();
                println!("liked music: {} songs", ids.len());
                c.set_like(ids[0], !c.db.song(ids[0]).unwrap().liked);
                c.account.likes = true;
                c.set_like(ids[1], !c.db.song(ids[1]).unwrap().liked);
                c.yt_new_playlist("Fresh".into(), ids[1] as i32);
                c.yt_add(1, ids[0] as i32);
            }),
            (4, "", |c| {
                println!("own: {:?}, {} albums", c.account.library.editable, c.account.library.albums.len());
                c.open(View::Page { id: "VLPL9".into(), params: String::new() })
            }),
            (4, "yt-own", |c| {
                println!("own page: {}, {} songs", c.app().get_yt_own(), c.shown().len());
                c.yt_rename("Desert road".into());
                c.yt_take_out(c.shown()[0].id);
            }),
            (4, "yt-emptied", |c| {
                println!("after: {:?} {} songs", c.app().get_list_title().as_str(), c.shown().len());
                c.app().set_dialog("yt-delete".into());
            }),
            (2, "yt-delete", |c| {
                c.app().set_dialog("".into());
                c.yt_delete();
            }),
            (4, "", |c| {
                println!("deleted: {:?}", c.account.library.editable);
                c.open(View::Page { id: "VLOTHER".into(), params: String::new() })
            }),
            (4, "yt-other", |c| {
                println!("button {:?}", c.app().get_yt_saving().as_str());
                c.yt_save();
            }),
            (3, "", |c| {
                println!("button {:?}", c.app().get_yt_saving().as_str());
                c.open(View::Page { id: "VLLM".into(), params: String::new() })
            }),
            (3, "", |c| {
                let id = c.shown()[1].id;
                c.set_like(id, !c.db.song(id).unwrap().liked);
                c.open(View::Search);
                c.open(View::Library);
            }),
            // The stand-in ends the session once a like is taken back.
            (2, "", |c| c.open(View::Page { id: "VLLM".into(), params: String::new() })),
            (6, "yt-ended", |c| {
                println!(
                    "ended: state {:?}, {:?}, {} playlists, file {}",
                    c.app().get_yt_state().as_str(),
                    c.app().get_yt_error().as_str(),
                    c.account.library.playlists.len(),
                    c.data.join("youtube.bin").exists()
                );
                section(c, "youtube");
                c.yt_sign_in();
            }),
            (16, "yt-waiting", |c| {
                println!("window: {:?}", c.app().get_yt_state().as_str());
                // As a click would: from outside Core.
                let ui = c.ui.clone_strong();
                Timer::single_shot(Duration::ZERO, move || ui.global::<App>().invoke_yt_cancel());
            }),
            (12, "yt-cancelled", |c| {
                println!(
                    "cancelled: {:?} {:?}, folder left {}",
                    c.app().get_yt_state().as_str(),
                    c.app().get_yt_error().as_str(),
                    c.data.join("sign-in").exists()
                );
                // Now a window that hands over a session at once.
                // SAFETY: nothing else in this debug run reads the environment meanwhile.
                unsafe { std::env::set_var("TELEMUSIC_SIGN_IN", "session") };
                c.yt_sign_in();
            }),
            (12, "", |c| {
                println!("handed over: {:?} {:?}", c.app().get_yt_state().as_str(), c.app().get_yt_error().as_str())
            }),
        ],
        // A copy that arrives slowly, or breaks off: the song never stops for it.
        "upgrade" => {
            fn at(c: &mut Core) {
                println!(
                    "{} {:?} playing={} buffering={} copy={}",
                    c.app().get_time_now(),
                    c.app().get_quality().as_str(),
                    c.app().get_playing(),
                    c.app().get_buffering(),
                    c.copy.is_some()
                );
            }
            let mut out: Vec<Stop> = vec![
                (18, "", |c| {
                    c.app().set_dialog("".into());
                    let id = a_playlist(c);
                    c.open(View::Page { id, params: String::new() })
                }),
                (12, "", |c| {
                    c.player.set_volume(0.0);
                    c.quick = c.shown().iter().map(|s| s.id).take(4).collect();
                    c.addon_find(std::env::var("TELEMUSIC_ADDON").unwrap_or_default());
                }),
                (4, "", |c| c.addon_add()),
                (2, "", |c| {
                    c.play_list(c.quick.clone(), 0);
                    c.app().set_player_open(true);
                }),
            ];
            out.extend((0..7).map(|_| (2, "", at as fn(&mut Core))));
            out.push((1, "upgrading", |c| c.set_playing(false)));
            out.push((4, "", at));
            out.push((1, "", |c| {
                c.set_playing(true);
                c.seek_to(Duration::from_secs(60))
            }));
            out.extend((0..8).map(|_| (2, "", at as fn(&mut Core))));
            out.push((1, "upgraded", |_| {}));
            out
        }
        "addons" => vec![
            (18, "", |c| {
                if std::env::var("TELEMUSIC_LIGHT").is_ok() {
                    c.pick_theme("latte");
                }
                let id = a_playlist(c);
                c.open(View::Page { id, params: String::new() })
            }),
            (12, "", |c| {
                c.player.set_volume(0.0);
                c.quick = c.shown().iter().map(|s| s.id).take(4).collect();
                section(c, "addons");
            }),
            (2, "addons-empty", |c| c.addon_find(std::env::var("TELEMUSIC_ADDON").unwrap_or_default())),
            (5, "addon-asks", |c| c.addon_add()),
            (2, "addons", |c| {
                let id = c.addons.list[0].manifest.id.clone();
                c.addon_set(&id, "quality", "Hi-Res");
                c.addon_set(&id, "key", "trial-key");
                let ids = c.quick.clone();
                c.play_list(ids, 0);
                watch(std::time::Instant::now(), "original");
            }),
            (28, "addon-settings", |c| {
                now(c, "first song, 14 s on");
                println!(
                    "copy: {:?}, signal {:?}",
                    c.copy,
                    c.app().get_signal().iter().map(|f| f.value.to_string()).collect::<Vec<_>>()
                );
                println!("lyrics: {} lines", c.app().get_lyrics().row_count());
                section(c, "audio");
            }),
            (2, "addon-signal", |c| c.next()),
            (24, "", |c| {
                now(c, "second song, whose copy is too short");
                println!("copy: {:?}", c.copy);
                c.previous();
                c.previous();
            }),
            (6, "", |c| {
                now(c, "first song again");
                println!(
                    "copy: {:?}, kept {:?}",
                    c.copy,
                    c.db.song(c.quick[0]).and_then(|s| s.path).map(|p| crate::addons::is_copy(&p))
                );
                c.change_addons(|l| l.clear());
                let ids = c.quick.clone();
                c.play_list(ids, 0);
            }),
            (20, "", |c| {
                now(c, "first song, addon removed");
                println!(
                    "copy: {:?}, kept {:?}",
                    c.copy,
                    c.db.song(c.quick[0]).and_then(|s| s.path).map(|p| crate::addons::is_copy(&p))
                );
            }),
        ],
        _ => vec![
            (0, "", |c| now(c, "right after starting")),
            (5, "back-again", |c| c.toggle_play()),
            (9, "", |c| now(c, "4 s after Play")),
        ],
    }
}

/// As a click would: once nothing else holds the core.
fn call(c: &Core, f: impl FnOnce(App) + 'static) {
    let ui = c.ui.clone_strong();
    Timer::single_shot(Duration::ZERO, move || f(ui.global::<App>()));
}

/// What a script can't reach with clicks alone.
fn prepare(c: &mut Core, place: &str) {
    let on = place.ends_with(" on");
    match place.split_once(' ').unwrap_or((place, "")) {
        ("chat", _) => {
            c.app().set_tg_state("ready".into());
            c.open(View::Chat { id: 7, title: "Night drives".into() });
            c.app().set_empty_text("".into());
            let names = ["Paper Moons", "Low Tide", "Signal Fires", "Northbound", "Glass Hour", "Slow Orbit"];
            let songs: Vec<_> = (0..if place == "chat more" { 6 } else { 4 })
                .rev()
                .map(|i| crate::db::NewSong {
                    key: format!("7:{}", 100 + i),
                    title: names[i].into(),
                    artist: "The Test Band".into(),
                    duration: 200 + i as i64,
                    ..Default::default()
                })
                .collect();
            c.chat_arrived(7, &songs);
        }
        ("chats", _) => {
            c.app().set_tg_state("ready".into());
            let chat = |id: &str, title: &str, kind: &str| crate::Chat {
                id: id.into(),
                title: title.into(),
                kind: kind.into(),
            };
            let chats = vec![chat("7", "Night drives", "Channel"), chat("8", "Saved Messages", "Saved")];
            c.app().set_chats(crate::model(chats));
        }
        ("fall", _) => panic!("a mistake made on purpose"),
        ("account", _) => c.yt_enter(crate::account::Session {
            cookies: "SID=x; SAPISID=mock".into(),
            visitor: "Cgmock".into(),
            ..Default::default()
        }),
        ("like", id) => {
            let id = id.parse().unwrap();
            let liked = c.db.song(id).unwrap().liked;
            c.set_like(id, !liked)
        }
        ("offline", _) => call(c, move |a| a.invoke_set_offline(on)),
        ("play", ids) => {
            let ids = ids.split(',').filter_map(|i| i.parse().ok()).collect();
            c.play_list(ids, 0)
        }
        ("seek", s) => c.seek_to(Duration::from_secs(s.parse().unwrap())),
        ("download", id) => call(c, {
            let id = id.parse().unwrap();
            move |a| a.invoke_download(id)
        }),
        ("dialog", name) => c.app().set_dialog(name.into()),
        _ => {
            let place = place.to_owned();
            call(c, move |a| a.invoke_go(place.as_str().into()))
        }
    }
}

/// For a script that clicks in the window itself: takes the picture named in the file `want`,
/// writes what's playing beside it, and removes `want` when both are there.
fn answer(dir: &Path) {
    let want = dir.join("want");
    let Ok(text) = std::fs::read_to_string(&want) else { return };
    // "name" takes a picture; "name|page" goes somewhere first and leaves the picture for later.
    let name = match text.split_once('|') {
        Some((_, place)) => {
            with(|c| prepare(c, place));
            _ = std::fs::remove_file(want);
            return;
        }
        None => text,
    };
    shoot(dir, &name);
    with(|c| {
        let a = c.app();
        let state = format!(
            "page={} nav={} title={:?} song={:?} at={} playing={} buffering={} queue={} shuffle={} repeat={} volume={:.2} player={} panel={} dialog={:?} toast={:?} songs={} cards={} left={} fading={} queued={:?} turned={:?} waiting={} liked={:?} output={:?}",
            a.get_page(),
            a.get_nav(),
            a.get_list_title().as_str(),
            a.get_current().title.as_str(),
            a.get_time_now(),
            a.get_playing(),
            a.get_buffering(),
            a.get_queue().row_count(),
            a.get_shuffle(),
            a.get_repeat(),
            a.get_volume(),
            a.get_player_open(),
            a.get_side_panel(),
            a.get_dialog().as_str(),
            a.get_toast().as_str(),
            a.get_songs().row_count(),
            a.get_cards().row_count(),
            a.get_time_left(),
            c.player.fading(),
            a.get_queue().iter().take(6).map(|s| s.id).collect::<Vec<_>>(),
            a.get_turned_to().as_str(),
            c.db.setting("youtube_waiting").unwrap_or_default(),
            c.liked(Sort::Added).0.len(),
            c.output
        );
        _ = std::fs::write(dir.join(format!("{name}.txt")), state);
    });
    _ = std::fs::remove_file(want);
}

pub fn start() -> Option<Timer> {
    let dir = PathBuf::from(std::env::var_os("TELEMUSIC_SHOTS")?);
    let timer = Timer::default();
    let tour = std::env::var("TELEMUSIC_TOUR").unwrap_or_default();
    if tour == "watch" {
        timer.start(TimerMode::Repeated, Duration::from_millis(30), move || answer(&dir));
        return Some(timer);
    }
    if !tour.is_empty() {
        let mut left: std::collections::VecDeque<Stop> = stops(&tour).into();
        let mut wait = left.front()?.0;
        timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if wait > 0 {
                wait -= 1;
                return;
            }
            let Some((_, name, act)) = left.pop_front() else {
                _ = slint::quit_event_loop();
                return;
            };
            // The picture is of what the stop before this one led to.
            if !name.is_empty() {
                shoot(&dir, name);
            }
            with(act);
            wait = left.front().map_or(0, |s| s.0);
        });
        return Some(timer);
    }
    let mut step = 0;
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        step += 1;
        let shot = |name: &str| {
            shoot(&dir, name);
        };
        let say = |what: &str| {
            with(|c| {
                let a = c.ui.global::<App>();
                println!(
                    "{what}: {:?} at {} ({:.3}) playing={} buffering={} lyrics={} line={} queue={} toast={:?}",
                    a.get_current().title.as_str(),
                    a.get_time_now(),
                    a.get_position(),
                    a.get_playing(),
                    a.get_buffering(),
                    a.get_lyrics().row_count(),
                    a.get_lyric(),
                    a.get_queue().row_count(),
                    a.get_toast().as_str()
                );
            });
        };
        match step {
            14 => shot("home"),
            15 => {
                _ = with(|c| {
                    c.open(View::Search);
                    c.query = std::env::var("TELEMUSIC_QUERY").unwrap_or("Joji Glimpse of Us".into());
                    c.app().set_query(c.query.as_str().into());
                    c.run_search();
                })
            }
            22 => {
                shot("search");
                with(|c| {
                    c.player.set_volume(0.0);
                    let ids = c.shown().iter().map(|s| s.id).collect();
                    c.play_list(ids, 0);
                    let id = c.current.as_ref().unwrap().id;
                    c.set_like(id, !c.db.song(id).unwrap().liked);
                });
            }
            46 => say("after 12 s"),
            47 => _ = with(|c| c.seek_to(Duration::from_secs(120))),
            51 => {
                say("2 s after a seek to 2:00");
                with(|c| c.app().set_player_open(true));
            }
            54 => {
                shot("player");
                with(|c| c.app().set_vinyl(true));
            }
            57 => {
                shot("vinyl");
                with(|c| c.app().set_side_panel("queue".into()));
            }
            60 => {
                shot("queue");
                with(|c| {
                    c.app().set_player_open(false);
                    c.next();
                    c.open(View::Songs);
                });
            }
            68 => {
                say("4 s after Next");
                shot("songs");
                with(|c| {
                    c.set_playing(false);
                    let id = c.all_rows[0].id;
                    c.download(id);
                    c.open(View::Settings("".into()));
                });
            }
            72 => shot("settings"),
            74 => {
                _ = with(|c| {
                    c.kind = Kind::Albums;
                    c.app().set_search_kind("Albums".into());
                    c.open(View::Search);
                })
            }
            80 => {
                shot("albums");
                say("paused");
                with(|c| {
                    let card = c.app().get_cards().row_data(0).unwrap();
                    c.open(View::Page { id: card.id.into(), params: card.params.into() });
                });
            }
            88 => {
                shot("album");
                with(|c| println!("downloads: {:?}", c.db.counts()));
                _ = slint::quit_event_loop();
            }
            _ => {}
        }
    });
    Some(timer)
}
