//! The play order, following the Android app's PlaybackQueue: a base list the queue was
//! started from, plus "Next in Queue" songs that always play first and are used up.
use rand::seq::SliceRandom;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Default)]
pub struct Queue {
    original: Vec<i64>,
    base: Vec<i64>,
    index: Option<usize>,
    next_up: Vec<i64>,
    pub shuffle: bool,
    pub repeat: Repeat,
}

impl Queue {
    pub fn set(&mut self, ids: Vec<i64>, start: usize) {
        self.next_up.clear();
        self.original = ids.clone();
        if ids.is_empty() {
            self.base.clear();
            self.index = None;
            return;
        }
        let start = start.min(ids.len() - 1);
        if self.shuffle {
            self.base = shuffled(&ids, start);
            self.index = Some(0);
        } else {
            self.base = ids;
            self.index = Some(start);
        }
    }

    pub fn current(&self) -> Option<i64> {
        self.index.and_then(|i| self.base.get(i)).copied()
    }

    pub fn next_in_queue(&self) -> &[i64] {
        &self.next_up
    }

    pub fn up_next(&self) -> &[i64] {
        self.index.map_or(&[], |i| &self.base[i + 1..])
    }

    /// Returns true when nothing was playing: the song became the current one.
    pub fn play_next(&mut self, id: i64) -> bool {
        if self.current().is_none() {
            self.set(vec![id], 0);
            return true;
        }
        self.next_up.push(id);
        false
    }

    /// Row in the queue page: "Next in Queue" songs first, then "Up Next".
    pub fn jump(&mut self, row: usize) -> Option<i64> {
        if row < self.next_up.len() {
            self.next_up.drain(..row);
            return Some(self.take_next_up());
        }
        let i = self.index? + 1 + row - self.next_up.len();
        let id = *self.base.get(i)?;
        self.index = Some(i);
        Some(id)
    }

    pub fn remove(&mut self, row: usize) {
        if row < self.next_up.len() {
            self.next_up.remove(row);
            return;
        }
        let Some(cur) = self.index else { return };
        let i = cur + 1 + row - self.next_up.len();
        if i >= self.base.len() {
            return;
        }
        let id = self.base.remove(i);
        if self.shuffle {
            if let Some(p) = self.original.iter().position(|x| *x == id) {
                self.original.remove(p);
            }
        } else {
            self.original = self.base.clone();
        }
    }

    /// `auto` is a song ending by itself: Repeat One replays it, and the end of the list stops.
    pub fn next(&mut self, auto: bool) -> Option<i64> {
        let i = self.index?;
        if auto && self.repeat == Repeat::One {
            return self.current();
        }
        if !self.next_up.is_empty() {
            return Some(self.take_next_up());
        }
        if auto && self.repeat == Repeat::Off && i + 1 >= self.base.len() {
            return None;
        }
        self.index = Some(if i + 1 < self.base.len() { i + 1 } else { 0 });
        self.current()
    }

    /// Whether another song follows this one by itself.
    pub fn goes_on(&self) -> bool {
        self.index.is_some()
            && self.repeat != Repeat::One
            && (!self.next_up.is_empty() || !self.up_next().is_empty() || self.repeat == Repeat::All)
    }

    /// More songs at the end, leaving out those already there. Returns how many came in.
    pub fn extend(&mut self, ids: &[i64]) -> usize {
        let new: Vec<i64> = ids.iter().copied().filter(|id| !self.base.contains(id)).collect();
        self.base.extend(&new);
        self.original.extend(&new);
        new.len()
    }

    /// Moves a row of the queue page one place up. "Next in Queue" songs stay ahead of the rest.
    pub fn move_up(&mut self, row: usize) {
        if row > 0 && row < self.next_up.len() {
            self.next_up.swap(row, row - 1);
        } else if let (Some(i), true) = (self.index, row > self.next_up.len()) {
            let at = i + 1 + row - self.next_up.len();
            if at < self.base.len() {
                self.base.swap(at, at - 1);
                if !self.shuffle {
                    self.original = self.base.clone();
                }
            }
        }
    }

    /// Drags a row of the queue page to another place. "Next in Queue" songs stay ahead of the rest.
    pub fn move_to(&mut self, from: usize, to: usize) {
        let first = self.next_up.len();
        if from < first {
            let id = self.next_up.remove(from);
            self.next_up.insert(to.min(first - 1), id);
        } else if let Some(i) = self.index {
            let at = |row: usize| i + 1 + row.max(first) - first;
            if at(from) < self.base.len() {
                let id = self.base.remove(at(from));
                self.base.insert(at(to).min(self.base.len()), id);
                if !self.shuffle {
                    self.original = self.base.clone();
                }
            }
        }
    }

    /// The whole list and the place in it, to go on after a restart.
    pub fn saved(&self) -> (Vec<i64>, usize) {
        (self.base.clone(), self.index.unwrap_or(0))
    }

    pub fn previous(&mut self) -> Option<i64> {
        let i = self.index?;
        self.index = Some(if i > 0 { i - 1 } else { self.base.len() - 1 });
        self.current()
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        let Some(cur) = self.current() else { return };
        let at = self.original.iter().position(|x| *x == cur).unwrap_or(0);
        if self.shuffle {
            self.base = shuffled(&self.original, at);
            self.index = Some(0);
        } else {
            self.base = self.original.clone();
            self.index = Some(at);
        }
    }

    pub fn toggle_repeat(&mut self) {
        self.repeat = match self.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
    }

    // A used "Next in Queue" song joins the list after the one that was playing, so Previous
    // can return to it and turning shuffle off doesn't lose it.
    fn take_next_up(&mut self) -> i64 {
        let id = self.next_up.remove(0);
        let before = self.current();
        let i = self.index.map_or(0, |i| i + 1);
        self.base.insert(i, id);
        self.index = Some(i);
        match before.and_then(|b| self.original.iter().position(|x| *x == b)) {
            Some(p) => self.original.insert(p + 1, id),
            None => self.original.push(id),
        }
        id
    }
}

fn shuffled(ids: &[i64], first: usize) -> Vec<i64> {
    let mut rest = ids.to_vec();
    let id = rest.remove(first);
    rest.shuffle(&mut rand::rng());
    rest.insert(0, id);
    rest
}

#[cfg(test)]
mod tests {
    use super::*;
    fn q(n: i64, start: usize) -> Queue {
        let mut q = Queue::default();
        q.set((1..=n).collect(), start);
        q
    }
    #[test]
    fn ends_stops_or_wraps() {
        let mut a = q(2, 1);
        assert_eq!(a.next(true), None);
        assert_eq!(a.current(), Some(2));
        assert_eq!(a.next(false), Some(1));
        a.repeat = Repeat::One;
        assert_eq!(a.next(true), Some(1));
        assert_eq!(a.next(false), Some(2));
        a.repeat = Repeat::All;
        assert_eq!(a.next(true), Some(1));
    }
    #[test]
    fn play_next_goes_first_and_previous_returns() {
        let mut a = q(3, 0);
        a.play_next(9);
        a.play_next(8);
        assert_eq!(a.next(false), Some(9));
        assert_eq!(a.next(false), Some(8));
        assert_eq!(a.next(false), Some(2));
        assert_eq!(a.previous(), Some(8));
    }
    #[test]
    fn jump_and_remove_rows() {
        let mut a = q(4, 0);
        a.play_next(9);
        a.remove(1); // song 2
        assert_eq!(a.up_next(), &[3, 4]);
        assert_eq!(a.jump(2), Some(4));
        assert_eq!(a.next_in_queue(), &[9]);
    }
    #[test]
    fn shuffle_keeps_current_and_restores_order() {
        let mut a = q(50, 10);
        a.toggle_shuffle();
        assert_eq!(a.current(), Some(11));
        assert_eq!(a.up_next().len(), 49);
        a.toggle_shuffle();
        assert_eq!(a.current(), Some(11));
        assert_eq!(a.up_next()[0], 12);
    }
    #[test]
    fn empty_is_safe() {
        let mut a = Queue::default();
        assert_eq!(a.next(false), None);
        assert_eq!(a.previous(), None);
        assert!(a.up_next().is_empty());
        assert!(a.play_next(5));
        assert_eq!(a.current(), Some(5));
    }

    #[test]
    fn rows_are_dragged_within_their_part() {
        let mut a = q(5, 0);
        a.play_next(8);
        a.play_next(9);
        a.move_to(0, 4);
        assert_eq!(a.next_in_queue(), [9, 8]);
        a.move_to(5, 0); // song 5 can't pass Next in Queue
        assert_eq!(a.up_next(), [5, 2, 3, 4]);
        a.move_to(2, 99);
        assert_eq!(a.up_next(), [2, 3, 4, 5]);
        a.move_to(50, 1);
        assert_eq!((a.up_next().len(), a.current()), (4, Some(1)));
    }

    #[test]
    fn grows_and_moves() {
        let mut q = Queue::default();
        q.set(vec![1, 2, 3], 0);
        assert_eq!(q.extend(&[3, 4]), 1);
        q.play_next(9);
        q.move_up(1); // the first of Up Next can't pass Next in Queue
        assert_eq!((q.next_in_queue(), q.up_next()), (&[9][..], &[2, 3, 4][..]));
        q.move_up(3);
        assert_eq!(q.up_next(), [2, 4, 3]);
        assert!(q.goes_on());
        q.set(vec![1], 0);
        assert!(!q.goes_on());
        q.repeat = Repeat::All;
        assert!(q.goes_on());
    }
}
