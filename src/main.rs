#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! TeleMusic for PC: opens the window and its library, and keeps the clock running. What the app
//! does is in `app`; the other files each talk to one thing outside it, such as Telegram or the sound device.
mod account;
mod addons;
mod align;
mod app;
mod apple;
mod art;
mod backup;
mod card;
mod clips;
mod crash;
mod db;
mod dns;
mod early;
#[cfg(windows)]
mod exclusive;
#[cfg(windows)]
mod frame;
mod history;
mod import;
mod lyrics;
#[cfg(windows)]
mod media_keys;
mod mtproxy;
mod player;
mod queue;
mod session;
#[cfg(debug_assertions)]
mod shots;
mod sign_in;
#[cfg(windows)]
mod single;
mod sound;
mod spotify;
mod stream;
mod telegram;
mod themes;
mod tools;
mod updates;
mod web;
mod words;
mod youtube;

use addons::Addons;
use anyhow::{Context, Result};
use app::{ART, Core, View, card, model, on_ui, with};
use db::Db;
use player::Player;
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    time::Duration,
};

slint::include_modules!();

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(sign_in::FLAG) {
        return sign_in::run(args);
    }
    let dirs = directories::ProjectDirs::from("", "", "TeleMusic").context("No user folder")?;
    let data = std::env::var_os("TELEMUSIC_DATA").map_or_else(|| dirs.data_local_dir().to_owned(), PathBuf::from);
    #[cfg(windows)]
    let _only = match single::only(&data) {
        Ok(None) => {
            single::show_the_other();
            return Ok(());
        }
        only => only,
    };
    crash::guard(&data);
    for d in ["cache", "art"] {
        std::fs::create_dir_all(data.join(d))?;
    }
    let music =
        directories::UserDirs::new().and_then(|d| d.audio_dir().map(Path::to_owned)).unwrap_or_else(|| data.clone());
    let db = Db::open(&data.join("library.db"))?;
    db.forget_unplayed_streams()?;
    app::sweep_cache(&db, &data.join("cache"));
    dns::set_own(&db.setting("dns_own").unwrap_or_default());
    dns::pick(&db.setting("dns").unwrap_or_default());
    let addons = Addons::open(data.join("addons.bin"))?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(15));
    let http = http.redirect(web::careful()).dns_resolver(dns::Names::new()?).build()?;
    let ui = MainWindow::new()?;

    let window = ui.global::<App>();
    let volume = db.setting("volume").and_then(|v| v.parse().ok()).unwrap_or(1.0f32).clamp(0.0, 1.0);
    window.set_volume(volume);
    window.set_vinyl(db.setting("vinyl").as_deref() == Some("1"));
    window.set_tg_proxy(db.secret("tg_proxy").unwrap_or_default().into());
    let (h, dir, handle) = (http.clone(), data.join("art"), rt.handle().clone());
    window.on_art(move |url, size, _version| app::cover_for(&url, size as u32, &h, &dir, &handle));
    window.on_shade(|url, _version| {
        ART.with_borrow(|a| {
            a.shades
                .get(url.as_str())
                .map_or(slint::Color::from_argb_u8(0, 0, 0, 0), |c| slint::Color::from_rgb_u8(c.0, c.1, c.2))
        })
    });
    app::show_choices(&window, &db);
    let looks = themes::Looks::open(|k| db.setting(k));
    looks.show(&ui);
    app::connect(&ui);
    themes::connect(&ui);
    account::connect(&ui);
    updates::connect(&ui);
    card::connect(&ui);
    crash::connect(&window);
    spotify::connect(&ui);
    tools::keep_in(data.join("tools"));

    let mut player = Player::new();
    player.set_volume(volume * volume);
    // Trials keep their downloads apart from the user's own.
    let downloads = std::env::var_os("TELEMUSIC_DATA")
        .map_or_else(|| music.join("TeleMusic"), |d| PathBuf::from(d).join("downloads"));
    app::begin(Core::new(ui.clone_strong(), db, rt, http, data, downloads, player, addons, looks));
    let _closing = app::Closing;
    with(|c| {
        c.load_choices();
        c.open_account();
        c.open_likes();
        c.show_counts();
        c.show();
        c.go_on();
        c.connect_telegram();
        c.fill_info();
        c.load_spotify();
        c.greet();
        c.open_updates();
    });

    // Word by word, the light has to move smoothly; nothing runs here otherwise.
    let words = Timer::default();
    words.start(TimerMode::Repeated, Duration::from_millis(33), || _ = with(|c| c.light_words()));
    let timer = Timer::default();
    #[cfg(windows)]
    let tried_keys = Cell::new(false);
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        with(|c| {
            // The window has a handle only once it's on screen.
            #[cfg(windows)]
            if !tried_keys.replace(true) {
                c.keys = media_keys::Keys::new(&c.ui);
            }
            c.tick()
        });
    });
    // As soon as there's a window, so its own title bar is never seen.
    #[cfg(windows)]
    let _frame = {
        ui.global::<App>().set_own_frame(true);
        let (t, weak) = (std::rc::Rc::new(Timer::default()), ui.as_weak());
        let me = std::rc::Rc::downgrade(&t);
        t.start(TimerMode::Repeated, Duration::from_millis(1), move || {
            if weak.upgrade().is_none_or(|ui| frame::install(&ui))
                && let Some(t) = me.upgrade()
            {
                t.stop();
            }
        });
        let weak = ui.as_weak();
        ui.global::<App>().on_win_press_button(move |b| {
            if let Some(ui) = weak.upgrade() {
                frame::press_in(&ui, b)
            }
        });
        t
    };
    #[cfg(debug_assertions)]
    let _shots = shots::start();
    ui.run()?;
    Ok(())
}
