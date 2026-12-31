//! The keyboard's media keys, and the song in Windows' own media controls.
use crate::{MainWindow, db::Song, with};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use souvlaki::{
    MediaControlEvent as Event, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};
use std::time::Duration;

pub struct Keys(MediaControls);

impl Keys {
    pub fn new(ui: &MainWindow) -> Option<Self> {
        let window = ui.window().window_handle();
        let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
        let mut controls = MediaControls::new(PlatformConfig {
            dbus_name: "telemusic",
            display_name: "TeleMusic",
            hwnd: Some(handle.hwnd.get() as *mut _),
        })
        .ok()?;
        controls
            .attach(|event| {
                _ = slint::invoke_from_event_loop(move || {
                    with(|c| match event {
                        Event::Play if !c.playing => c.toggle_play(),
                        Event::Pause | Event::Stop if c.playing => c.toggle_play(),
                        Event::Toggle => c.toggle_play(),
                        Event::Next => c.next(),
                        Event::Previous => c.previous(),
                        Event::SetPosition(MediaPosition(to)) => c.seek_to(to),
                        Event::SeekBy(way, by) => {
                            let now = c.player.poll().position;
                            c.seek_to(if way == SeekDirection::Forward { now + by } else { now.saturating_sub(by) })
                        }
                        _ => {}
                    });
                });
            })
            .ok()?;
        Some(Self(controls))
    }

    pub fn song(&mut self, song: &Song) {
        _ = self.0.set_metadata(MediaMetadata {
            title: Some(&song.title),
            artist: Some(&song.artist),
            album: Some(&song.album).filter(|a| !a.is_empty()).map(String::as_str),
            cover_url: Some(song.art.as_str()).filter(|a| a.starts_with("https://")),
            duration: Some(Duration::from_secs(song.duration.max(0) as u64)),
        });
    }

    pub fn playback(&mut self, playing: bool, at: Duration) {
        let progress = Some(MediaPosition(at));
        _ = self.0.set_playback(if playing {
            MediaPlayback::Playing { progress }
        } else {
            MediaPlayback::Paused { progress }
        });
    }
}
