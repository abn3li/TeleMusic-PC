//! Finds where one copy of a song stands in another. A video often has a longer beginning than the
//! album's copy, so the same words come at another time. Compared by how they sound, which also
//! tells whether it's the same recording at all.
use crate::player::{Input, listen};
use anyhow::Result;
use std::time::Duration;

/// Samples a second to compare; enough for the voice and most of the music.
const RATE: usize = 8000;
/// How much of the song is compared.
pub const PIECE: Duration = Duration::from_secs(8);
/// How far apart the same moment may be.
pub const REACH: Duration = Duration::from_secs(28);
const STEP: usize = RATE / 100;
/// The same recording is well above this, also from another master; two others stay near 0.
const ALIKE: f32 = 0.5;

/// Seconds to add to a place in `song` for the same moment in `other`, by what is heard at `at`.
/// None when it can't be told from there.
pub fn shift(song: (Input, &str), other: (Input, &str), at: Duration) -> Result<Option<f64>> {
    let start = at.saturating_sub(REACH);
    let a = listen(song.0, song.1, at, PIECE, RATE)?;
    let b = listen(other.0, other.1, start, at - start + PIECE + REACH, RATE)?;
    Ok(find(&a, &b).map(|i| i as f64 / RATE as f64 - (at - start).as_secs_f64()))
}

/// How loudness changes, a hundred times a second.
fn beats(s: &[f32]) -> Vec<f32> {
    let loud: Vec<f32> = s
        .as_chunks::<STEP>()
        .0
        .iter()
        .map(|c| (c.iter().map(|x| x * x).sum::<f32>() / STEP as f32 + 1e-7).ln())
        .collect();
    loud.windows(2).map(|w| w[1] - w[0]).collect()
}

/// 1 for the same, 0 for nothing in common.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa.min(bb) < 1e-4 { 0.0 } else { ab / (aa * bb).sqrt() }
}

/// Where in `b` all of `a` is heard.
fn find(a: &[f32], b: &[f32]) -> Option<usize> {
    let (ea, eb) = (beats(a), beats(b));
    let mut rough: Vec<(f32, usize)> =
        eb.windows(ea.len().max(1)).enumerate().map(|(i, w)| (alike(&ea, w), i)).collect();
    rough.sort_by(|x, y| y.0.total_cmp(&x.0));
    let mut places: Vec<usize> = vec![];
    for (_, i) in rough {
        if places.len() == 10 {
            break;
        }
        if places.iter().all(|p| p.abs_diff(i) > 3) {
            places.push(i);
        }
    }
    let exact = |place: usize| {
        let middle = place * STEP;
        let near = middle.saturating_sub(STEP + STEP / 2)..=(middle + STEP + STEP / 2);
        near.filter_map(|i| Some((alike(a, b.get(i..i + a.len())?), i))).max_by(|x, y| x.0.total_cmp(&y.0))
    };
    let mut found: Vec<(f32, usize)> = places.into_iter().filter_map(exact).collect();
    found.sort_by(|x, y| y.0.total_cmp(&x.0));
    let best = *found.first().filter(|f| f.0 > ALIKE)?;
    // A loop sounds the same in several places: better told from further on.
    let sure = found.iter().all(|f| f.1.abs_diff(best.1) < STEP * 3 || f.0 < best.0 - 0.03);
    sure.then_some(best.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes of changing pitch and loudness, never twice the same.
    fn music(seed: u32, seconds: usize) -> Vec<f32> {
        let mut r = seed;
        let mut next = || {
            r = r.wrapping_mul(1664525).wrapping_add(1013904223);
            (r >> 16) as f32 / 65536.0
        };
        let mut out = vec![];
        while out.len() < seconds * RATE {
            let (pitch, loud, long) = (100.0 + next() * 900.0, 0.1 + next() * 0.8, 800 + (next() * 2400.0) as usize);
            out.extend((0..long).map(|i| (i as f32 * pitch * std::f32::consts::TAU / RATE as f32).sin() * loud));
        }
        out.truncate(seconds * RATE);
        out
    }

    #[test]
    fn the_same_moment_is_found() {
        let song = music(7, 40);
        let piece = &song[13 * RATE + 123..][..3 * RATE];
        // Quieter and a little rough, as another copy would be.
        let noise = music(9, 3);
        let other: Vec<f32> = piece.iter().zip(&noise).map(|(a, b)| a * 0.4 + b * 0.05).collect();
        assert_eq!(find(&other, &song), Some(13 * RATE + 123));
        assert_eq!(find(&music(8, 3), &song), None, "another song");
        assert_eq!(find(&vec![0.0; 3 * RATE], &song), None, "silence");
        let looped: Vec<f32> = (0..8).flat_map(|_| song[..2 * RATE].to_vec()).collect();
        assert_eq!(find(&looped[..4 * RATE], &looped), None, "a loop could be anywhere");
    }
}
