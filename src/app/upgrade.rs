//! Swaps the song that plays for an addon's lossless copy while it plays. The original starts at
//! once; the copy arrives behind it, and takes over at the same moment of the song.
use super::{Core, on_ui};
use crate::{
    addons::{self, Copy},
    align,
    db::Song,
    player::{Input, Now},
    stream::{self, StreamFile},
};
use slint::ComponentHandle;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How much of the copy must be here past the place it takes over.
const AHEAD: Duration = Duration::from_secs(10);
/// How much of the original must be here before the copy starts to arrive.
const SAFE: Duration = Duration::from_secs(20);
/// Time to open the copy and find the place in it. Longer after each try that came too late.
const LEAD: Duration = Duration::from_secs(1);
const LONGEST_LEAD: Duration = Duration::from_secs(8);

/// The next song's copy, arriving before its turn.
pub struct Ahead {
    id: i64,
    since: Instant,
    copy: Copy,
    file: StreamFile,
}

pub struct Upgrade {
    /// The start of the song it belongs to.
    ticket: u64,
    id: i64,
    since: Instant,
    copy: Option<Copy>,
    opening: bool,
    file: Option<StreamFile>,
    lead: Duration,
    /// The percentage shown.
    told: u64,
    /// The original, to compare a copy with that only may be the same.
    pub original: Option<(Original, String)>,
    /// Seconds the same moment comes later in the copy, once that's known.
    shift: Option<f64>,
    comparing: bool,
    /// Times it couldn't be told, and where to try again.
    unsure: (u32, Duration),
    /// The whole copy, kept once it turns out to be the same song.
    whole: Option<PathBuf>,
}

/// What the song plays from.
pub enum Original {
    File(PathBuf),
    Stream(StreamFile),
}

impl Original {
    fn input(&self) -> Option<Input> {
        match self {
            Self::File(p) => std::fs::File::open(p).ok().map(Input::File),
            Self::Stream(s) => Some(Input::Stream(s.again())),
        }
    }
}

/// A kept copy that was compared by ear, so its length says nothing against it.
pub fn is_compared(path: &str) -> bool {
    Path::new(path).file_stem().is_some_and(|s| s.to_string_lossy().ends_with(".fit.addon"))
}

/// Whether the copy can take over at `at` and not run dry after it. `have` bytes from its start
/// are here, and `got` of its `size` in all, which came in `took`.
fn enough(have: u64, got: u64, size: u64, took: Duration, at: Duration, length: Duration) -> bool {
    if have >= size {
        return true;
    }
    let (at, length) = (at.as_secs_f64(), length.as_secs_f64().max(1.0));
    // Loud parts take more room than quiet ones, so a little more than the average.
    let needed = ((at + AHEAD.as_secs_f64()) / length + 0.03) * size as f64;
    let rest = (size - got) as f64 / (got as f64 / took.as_secs_f64().max(0.1));
    have as f64 >= needed && rest < (length - at) * 0.7
}

impl Core {
    /// Looks for a better copy of the song that starts now.
    pub fn begin_upgrade(&mut self, song: &Song) {
        let (asker, wanted) = (self.addons.asker(), song.clone());
        self.rt.spawn(async move { asker.look(&wanted).await });
        let ahead = self.ahead.take().filter(|a| a.id == song.id && !a.file.failed());
        let since = ahead.as_ref().map_or_else(Instant::now, |a| a.since);
        let (copy, file) = ahead.map(|a| (a.copy, a.file)).unzip();
        self.upgrade = Some(Upgrade {
            ticket: self.ticket,
            id: song.id,
            since,
            copy,
            opening: false,
            file,
            lead: LEAD,
            told: 0,
            original: None,
            shift: None,
            comparing: false,
            unsure: (0, Duration::ZERO),
            whole: None,
        });
    }

    /// Begins to fetch the next song's copy, once nothing is still arriving for this one.
    pub fn upgrade_ahead(&mut self, song: &Song) {
        let here = song.path.as_deref().is_some_and(addons::is_copy);
        if here || self.upgrade.is_some() || self.ahead.as_ref().is_some_and(|a| a.id == song.id) {
            return;
        }
        let Some(copy) = self.addons.asker().known(song.id) else { return };
        // One to compare first needs the song to play.
        if copy.unsure || !self.player.lasts(1.0) || !self.prefetching.insert(format!("addon-file:{}", song.id)) {
            return;
        }
        let id = song.id;
        let dest = self.data.join("cache").join(format!("{id}.addon.{}", copy.ext));
        let work = stream::open(stream::Origin::addon(copy.clone()), dest, move |p| on_ui(move |c| c.cached(id, &p)));
        self.spawn(work, move |c, r| {
            c.prefetching.remove(&format!("addon-file:{id}"));
            // Its turn may have come meanwhile, or another song's.
            if let Ok(file) = r
                && c.coming().is_some_and(|s| s.id == id)
            {
                c.ahead = Some(Ahead { id, since: Instant::now(), copy, file });
            }
        });
    }

    /// All of a copy came that may be another recording.
    fn maybe_cached(&mut self, id: i64, path: PathBuf) {
        let playing = self.current.as_ref().is_some_and(|s| s.id == id);
        match &mut self.upgrade {
            Some(u) if u.id == id => u.whole = Some(path),
            _ if playing && self.copy.is_some() => self.cached(id, &path),
            _ => _ = std::fs::remove_file(path),
        }
    }

    /// Compares the copy with what's playing, on a thread of its own.
    fn compare(&mut self, at: Duration, ext: &'static str) {
        let Some(u) = &mut self.upgrade else { return };
        let (Some(copy), Some((from, kind))) = (&u.file, &u.original) else { return };
        let (Some(song), copy, kind, ticket) = (from.input(), copy.again(), kind.clone(), u.ticket) else { return };
        u.comparing = true;
        let work = async move {
            tokio::task::spawn_blocking(move || align::shift((song, &kind), (Input::Stream(copy), ext), at)).await?
        };
        self.spawn(work, move |c, r| {
            let Some(u) = c.upgrade.as_mut().filter(|u| u.ticket == ticket) else { return };
            #[cfg(debug_assertions)]
            println!("compared at {at:?}: {r:?}");
            u.comparing = false;
            match r {
                Ok(Some(shift)) => u.shift = Some(shift),
                // A quiet place or a spoken beginning: asked again further on.
                Ok(None) if u.unsure.0 < 3 => u.unsure = (u.unsure.0 + 1, at + Duration::from_secs(10)),
                _ => {
                    let id = u.id;
                    c.give_up_upgrade(id)
                }
            }
        });
    }

    /// Its copy is another recording, or didn't come: the original stays.
    fn give_up_upgrade(&mut self, id: i64) {
        if let Some(path) = self.upgrade.take().and_then(|u| u.whole) {
            _ = std::fs::remove_file(path);
        }
        self.addons.refuse(id);
        if let Some(path) = self.db.song(id).and_then(|s| s.path).filter(|p| addons::is_copy(p)) {
            _ = std::fs::remove_file(path);
            _ = self.db.set_file(id, None, false);
        }
        self.show_signal();
    }

    /// Ten times a second while a song sounds.
    pub fn upgrade_tick(&mut self, now: &Now) {
        let told = self.player.swap_result();
        if let Some(Ok(())) = told {
            #[cfg(debug_assertions)]
            println!(
                "upgraded at {:?}, {:?} after its start",
                now.position,
                self.upgrade.as_ref().map(|u| u.since.elapsed())
            );
            if let Some(u) = self.upgrade.take()
                && let Some(copy) = u.copy
            {
                self.copy = Some((copy.from, copy.detail));
                self.compared = copy.unsure;
                if let Some(path) = u.whole {
                    self.cached(u.id, &path);
                }
            }
            return self.show_signal();
        }
        let Some(id) = self.upgrade.as_ref().map(|u| u.id) else { return };
        let (length, level) = (self.length(), self.level(id));
        let ui = self.ui.clone_strong();
        let Some(u) = &mut self.upgrade else { return };
        let ticket = u.ticket;
        if let Some(Err(why)) = &told {
            #[cfg(debug_assertions)]
            eprintln!("no upgrade: {why}");
            _ = why;
            return self.give_up_upgrade(id);
        }
        let Some(copy) = &u.copy else {
            u.copy = self.addons.asker().known(id);
            // It has had time to begin looking, and it's over.
            if u.copy.is_none() && u.since.elapsed() > Duration::from_secs(1) && !self.addons.looking(id) {
                self.upgrade = None;
            }
            return;
        };
        let Some(file) = &u.file else {
            // Both at once could make the song that's playing stop for air.
            let safe = SAFE.as_secs_f64() / length.as_secs_f64().max(1.0);
            if u.opening || now.loading || !self.player.lasts(safe) {
                return;
            }
            u.opening = true;
            let unsure = copy.unsure;
            let name = if unsure { "fit.addon" } else { "addon" };
            let dest = self.data.join("cache").join(format!("{id}.{name}.{}", copy.ext));
            let origin = stream::Origin::addon(copy.clone());
            let work = stream::open(origin, dest, move |path| {
                on_ui(move |c| if unsure { c.maybe_cached(id, path) } else { c.cached(id, &path) })
            });
            return self.spawn(work, move |c, r| {
                let Some(u) = c.upgrade.as_mut().filter(|u| u.ticket == ticket) else { return };
                match r {
                    Ok(f) => (u.file, u.since) = (Some(f), Instant::now()),
                    Err(_) => c.give_up_upgrade(id),
                }
            });
        };
        let (have, got, size) = (file.arrived(), file.got(), file.len());
        if have < size && file.failed() {
            return self.give_up_upgrade(id);
        }
        let percent = got * 100 / size.max(1);
        let told = std::mem::replace(&mut u.told, percent);
        let (ext, lead, took, unsure) = (copy.ext, u.lead, u.since.elapsed(), copy.unsure);
        let length = now.duration.filter(|d| !d.is_zero()).unwrap_or(length);
        let at = now.position + lead;
        // Too near the end to be worth it; what has come is kept for the next time.
        let worth = at + Duration::from_secs(5) < length;
        if percent != told && percent > 0 {
            ui.global::<crate::App>().set_quality(format!("Upgrading {percent}%").into());
        }
        if unsure && u.shift.is_none() {
            let all = at + align::PIECE + align::REACH;
            if worth
                && !now.loading
                && !u.comparing
                && at >= u.unsure.1
                && enough(have, got, size, took, all.min(length), length)
            {
                self.compare(at, ext);
            }
            return;
        }
        // An unknown moment of the copy needs more of it, and its length isn't the song's.
        let shift = u.shift.unwrap_or(0.0);
        let there = at + Duration::from_secs_f64(shift.max(0.0));
        let same = if unsure { Duration::ZERO } else { length };
        if worth && !now.loading && !self.player.swapping() && enough(have, got, size, took, there, length) {
            let (input, level) = (Input::Stream(file.again()), level);
            u.lead = (lead * 2).min(LONGEST_LEAD);
            if self.player.swap(input, ext, (at, shift), same, level).is_err() {
                self.give_up_upgrade(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_over_only_when_it_wont_run_dry() {
        let s = Duration::from_secs;
        // A 200 second song of 40 MB, a fifth of a megabyte a second.
        let ok = |have: u64, took, at| enough(have * 1_000_000, have * 1_000_000, 40_000_000, s(took), s(at), s(200));
        assert!(ok(8, 2, 10));
        assert!(!ok(3, 1, 10), "not far enough ahead");
        assert!(!ok(8, 40, 10), "comes about as fast as it plays");
        assert!(!ok(8, 2, 60), "the place isn't here yet");
        assert!(ok(40, 100, 190), "all of it is here");
    }
}
