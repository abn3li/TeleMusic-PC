//! The equalizer, loudness and the signal path.
use super::downloads::extension;
use super::rows::model;
use super::{Core, with};
use crate::{
    App, Fact,
    db::{Song, Source},
    sound::{MAX_DB, PRESETS},
    youtube,
};
use serde::{Deserialize, Serialize};
use slint::Model;
use std::time::{Duration, Instant};

pub fn kind_of(s: &Song) -> String {
    let ext =
        s.path.as_ref().and_then(|p| std::path::Path::new(p).extension()).map(|e| e.to_string_lossy().to_uppercase());
    match (s.source, ext) {
        (Source::YouTube, Some(e)) if e != "M4A" => e,
        (Source::YouTube, _) => "AAC".into(),
        (_, Some(e)) => e,
        _ => extension(s).to_uppercase(),
    }
}

/// The equalizer as one sound device has it.
#[derive(Serialize, Deserialize)]
struct Kept {
    on: bool,
    preset: String,
    gains: [f32; 10],
}

/// What Windows calls the device it plays through.
fn output_name() -> Option<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    Some(rodio::cpal::default_host().default_output_device()?.description().ok()?.name().to_owned())
}

impl Core {
    /// The equalizer of the device in use. One never heard before begins with what was set first.
    pub fn load_sound(&mut self) {
        let kept = self.db.setting(&format!("eq:{}", self.output)).and_then(|v| serde_json::from_str(&v).ok());
        let kept = kept.unwrap_or_else(|| Kept {
            on: self.on("eq_on", false),
            preset: self.db.setting("eq_preset").unwrap_or_else(|| "Flat".into()),
            gains: self.db.setting("eq_gains").and_then(|g| serde_json::from_str(&g).ok()).unwrap_or_default(),
        });
        self.sound_on = kept.on;
        self.gains = PRESETS.iter().find(|p| p.0 == kept.preset).map_or(kept.gains, |p| p.1);
        self.preset = kept.preset;
        self.show_sound();
    }

    /// Now and then: headphones plugged in or out bring their own equalizer.
    pub fn look_at_output(&mut self) {
        if self.looking_at_output.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.looking_at_output = Some(Instant::now());
        self.spawn(async { tokio::task::spawn_blocking(output_name).await.ok().flatten() }, |c, name| {
            if let Some(name) = name.filter(|n| *n != c.output) {
                c.app().set_eq_output(name.as_str().into());
                c.output = name;
                c.load_sound();
            }
        });
    }

    pub fn show_sound(&self) {
        self.player.sound.set(if self.sound_on { self.gains } else { [0.0; 10] });
        let app = self.app();
        app.set_eq_on(self.sound_on);
        app.set_eq_preset(self.preset.as_str().into());
        app.set_eq_gains(model(self.gains.to_vec()));
    }

    pub fn set_band(&mut self, i: usize, gain: f32) {
        self.gains[i] = gain.clamp(-MAX_DB, MAX_DB);
        self.preset = "Custom".into();
        // Moving a band is asking to hear it.
        self.sound_on = true;
        self.player.sound.set(self.gains);
        let app = self.app();
        app.set_eq_on(true);
        app.set_eq_preset("Custom".into());
        app.get_eq_gains().set_row_data(i, self.gains[i]);
        self.keep_sound();
    }

    pub fn keep_sound(&self) {
        let kept = Kept { on: self.sound_on, preset: self.preset.clone(), gains: self.gains };
        let kept = serde_json::to_string(&kept).unwrap_or_default();
        _ = self.db.set_setting(&format!("eq:{}", self.output), &kept);
    }

    pub fn level(&self, song: i64) -> f32 {
        if self.normalize { self.db.loudness(song).map_or(0.0, |l| l.level()) } else { 0.0 }
    }

    pub fn keep_loudness(&self) {
        if let (Some(s), Some(l)) = (&self.current, self.player.loudness()) {
            _ = self.db.set_loudness(s.id, l);
        }
    }

    pub fn show_signal(&self) {
        let mut out: Vec<Fact> = vec![];
        let mut add = |name: &str, value: String| out.push(Fact { name: name.into(), value: value.into() });
        let kind = self
            .current
            .as_ref()
            .map_or_else(String::new, |s| if self.standing_in(s.id) { "AAC".into() } else { kind_of(s) });
        if let (Some(s), Some((rate, channels, device, level))) = (&self.current, self.player.path()) {
            let khz = |r: u32| format!("{} kHz", r as f32 / 1000.0);
            let from = match s.source {
                Source::Telegram if self.standing_in(s.id) => "YouTube copy of a Telegram song",
                Source::Telegram => "Telegram",
                Source::YouTube => "YouTube Music",
                Source::File => "File on this PC",
            };
            match &self.copy {
                Some((addon, kind)) => add("Source", format!("{addon}, {kind}")),
                None => add("Source", format!("{from}, {kind}")),
            }
            add(
                "Decoder",
                format!(
                    "{}, {}",
                    khz(rate),
                    match channels {
                        1 => "mono".to_owned(),
                        2 => "stereo".to_owned(),
                        n => format!("{n} channels"),
                    }
                ),
            );
            let exact = self.player.is_exact();
            if self.normalize && !exact {
                add(
                    "Normalization",
                    if self.db.loudness(s.id).is_some() {
                        format!("{level:+.1} dB")
                    } else {
                        "Measuring this song".into()
                    },
                );
            }
            if self.sound_on && !exact {
                add("Equalizer", self.preset.clone());
            }
            let volume = self.app().get_volume();
            add("Volume", format!("{:.0}%", volume * 100.0));
            if exact {
                let whole = volume >= 0.9995;
                add(
                    "Output",
                    format!(
                        "{}, straight to the device. {}",
                        khz(device),
                        if whole { "Bit-perfect" } else { "Turn the volume to 100% for bit-perfect" }
                    ),
                );
            } else if let Some(why) = &self.player.inexact {
                add("Output", format!("{}, not bit-perfect: {why}", khz(device)));
            } else {
                add(
                    "Output",
                    if device == rate {
                        format!("{}, the song's own rate", khz(device))
                    } else {
                        format!("{}, converted from {}", khz(device), khz(rate))
                    },
                );
            }
        }
        if let (Some(_), Some((rate, ..))) = (&self.current, self.player.path()) {
            let kind = self.copy.as_ref().map_or(kind, |c| c.1.clone());
            let rate = if kind.contains("kHz") { String::new() } else { format!(" {} kHz", rate as f32 / 1000.0) };
            self.app().set_quality(format!("{kind}{rate}").into());
        }
        self.app().set_signal(model(out));
    }
}

pub fn connect(app: &App) {
    on!(app.on_set_eq, |c, v| {
        c.sound_on = v;
        c.keep_sound();
        c.show_sound()
    });
    on!(app.on_set_preset, |c, name| {
        if let Some(p) = PRESETS.iter().find(|p| p.0 == name.as_str()) {
            c.preset = p.0.into();
            c.gains = p.1;
            c.sound_on = true;
            c.keep_sound();
            c.show_sound()
        }
    });
    on!(app.on_set_band, |c, i, gain| c.set_band(i as usize, gain));
    on!(app.on_set_exact, |c, v| {
        c.keep("bit_perfect", v);
        c.player.exact = v;
        c.app().set_exact(v);
        // The song playing goes on through the new way out.
        if c.playing
            && !c.idle
            && let Some(s) = c.current.clone()
        {
            let at = c.resume_at;
            c.start(s, at)
        }
    });
    on!(app.on_set_crossfade, |c, s| {
        c.crossfade = s.clamp(0, 12) as u64;
        _ = c.db.set_setting("crossfade", &c.crossfade.to_string());
        c.app().set_crossfade(s)
    });
    on!(app.on_set_yt_quality, |c, name| {
        youtube::set_quality(&name);
        _ = c.db.set_setting("youtube_quality", youtube::quality().0);
        c.app().set_yt_quality(youtube::quality().0.into());
        c.links.clear();
    });
    on!(app.on_set_crossfade_albums, |c, v| {
        c.keep("crossfade_keep_albums", v);
        c.keep_albums = v;
        c.app().set_crossfade_albums(v)
    });
    on!(app.on_set_crossfade_skips, |c, v| {
        c.keep("crossfade_skips", v);
        c.fade_skips = v;
        c.app().set_crossfade_skips(v)
    });
    on!(app.on_set_normalize, |c, v| {
        c.normalize = v;
        c.keep("normalize", v);
        c.app().set_normalize(v);
        c.show_signal();
        if v {
            c.toast("Heard from the next song on")
        }
    });
}
