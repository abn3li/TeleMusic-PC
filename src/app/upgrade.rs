//! Swaps the song that plays for an addon's lossless copy while it plays. The original starts at
//! once; the copy arrives behind it, and takes over at the same moment of the song.
use super::{Core, on_ui};
use crate::{
    addons::{self, Copy},
    db::Song,
    player::{Input, Now},
    stream::{self, StreamFile},
};
use std::time::{Duration, Instant};

/// How much of the copy must be here past the place it takes over.
const AHEAD: Duration = Duration::from_secs(10);
/// How much of the original must be here before the copy starts to arrive.
const SAFE: Duration = Duration::from_secs(20);
/// Time to open the copy and find the place in it. Longer after each try that came too late.
const LEAD: Duration = Duration::from_secs(1);
const LONGEST_LEAD: Duration = Duration::from_secs(8);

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
        self.upgrade = Some(Upgrade {
            ticket: self.ticket,
            id: song.id,
            since: Instant::now(),
            copy: None,
            opening: false,
            file: None,
            lead: LEAD,
            told: 0,
        });
    }

    /// Its copy is another recording, or didn't come: the original stays.
    fn give_up_upgrade(&mut self, id: i64) {
        self.upgrade = None;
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
            println!("upgraded at {:?}", now.position);
            if let Some(copy) = self.upgrade.take().and_then(|u| u.copy) {
                self.copy = Some((copy.from, copy.detail));
            }
            return self.show_signal();
        }
        let Some(id) = self.upgrade.as_ref().map(|u| u.id) else { return };
        let (length, level) = (self.length(), self.level(id));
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
            let dest = self.data.join("cache").join(format!("{id}.addon.{}", copy.ext));
            let origin = stream::Origin::Addon(copy.clone());
            let work = stream::open(origin, dest, move |path| on_ui(move |c| c.cached(id, &path)));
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
        let (ext, lead, took) = (copy.ext, u.lead, u.since.elapsed());
        let length = now.duration.filter(|d| !d.is_zero()).unwrap_or(length);
        let at = now.position + lead;
        // Too near the end to be worth it; what has come is kept for the next time.
        let worth = at + Duration::from_secs(5) < length;
        if worth && !now.loading && !self.player.swapping() && enough(have, got, size, took, at, length) {
            let (input, level) = (Input::Stream(file.again()), level);
            u.lead = (lead * 2).min(LONGEST_LEAD);
            if self.player.swap(input, ext, at, length, level).is_err() {
                return self.give_up_upgrade(id);
            }
        }
        if percent != told && percent > 0 {
            self.app().set_quality(format!("Upgrading {percent}%").into());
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
