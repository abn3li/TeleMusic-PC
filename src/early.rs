//! Lets an MP4 that comes in fragments, as YouTube's do, start from its first piece. The decoder
//! looks at the head of every fragment before the first sound, and so would wait for nearly the
//! whole song. During that look the fragments after the first are shown to it as one part it can
//! skip; it comes back to the start for the sound itself, and reads everything as it is.
use std::io::{self, Read, Seek, SeekFrom};

pub struct Early<R> {
    inner: R,
    pos: u64,
    len: u64,
    /// Where the first fragment ends, while the decoder is still looking.
    cut: Option<u64>,
    shown: bool,
}

impl<R: Read + Seek> Early<R> {
    pub fn new(mut inner: R, len: u64) -> io::Result<Self> {
        let cut = first_end(&mut inner, len).unwrap_or(None);
        inner.seek(SeekFrom::Start(0))?;
        Ok(Self { inner, pos: 0, len, cut, shown: false })
    }
}

/// The end of the first fragment, if there are more after it.
fn first_end(file: &mut (impl Read + Seek), len: u64) -> io::Result<Option<u64>> {
    let (mut at, mut moov, mut moof) = (0, false, false);
    // A few parts at most come before the sound.
    for _ in 0..12 {
        let mut head = [0; 8];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head)?;
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let end = at + size;
        // 0 and 1 stand for sizes written elsewhere.
        if size < 8 || end > len {
            break;
        }
        match &head[4..] {
            b"moov" => moov = true,
            b"moof" => moof = true,
            b"mdat" => return Ok(Some(end).filter(|e| moov && moof && (8..u32::MAX as u64).contains(&(len - e)))),
            _ => {}
        }
        at = end;
    }
    Ok(None)
}

impl<R: Read + Seek> Read for Early<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(cut) = self.cut else {
            let n = self.inner.read(buf)?;
            self.pos += n as u64;
            return Ok(n);
        };
        let n = if self.pos < cut {
            let room = buf.len().min((cut - self.pos) as usize);
            self.inner.read(&mut buf[..room])?
        } else {
            self.shown = true;
            let mut head = *b"\0\0\0\0free";
            head[..4].copy_from_slice(&((self.len - cut) as u32).to_be_bytes());
            let n = buf.len().min(self.len.saturating_sub(self.pos) as usize);
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = head.get((self.pos - cut) as usize + i).copied().unwrap_or(0);
            }
            n
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for Early<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        // Back at the start after the look: from here on it's for the sound.
        if self.shown && to == SeekFrom::Start(0) {
            self.cut = None;
        }
        let to = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = to.ok_or(io::ErrorKind::InvalidInput)?;
        self.inner.seek(SeekFrom::Start(self.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::{Decoder, Source};
    use std::{
        fs::File,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering::Relaxed},
        },
        time::Duration,
    };

    /// Remembers the furthest byte asked for.
    struct Far(File, Arc<AtomicU64>);
    impl Read for Far {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(b)?;
            self.1.fetch_max(self.0.stream_position()?, Relaxed);
            Ok(n)
        }
    }
    impl Seek for Far {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    // Needs ffmpeg: cargo test -- --ignored
    #[test]
    #[ignore]
    fn fragments_start_early_and_sound_the_same() {
        let file = std::env::temp_dir().join(format!("telemusic-early-{}.m4a", std::process::id()));
        for flags in ["+frag_keyframe+empty_moov+default_base_moof", "+dash+global_sidx", "+faststart", ""] {
            let mut make = std::process::Command::new("ffmpeg");
            make.args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=d=60:c=pink",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-frag_duration",
                "10000000",
            ]);
            if !flags.is_empty() {
                make.args(["-movflags", flags]);
            } else {
                make = std::process::Command::new("ffmpeg");
                make.args([
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "anoisesrc=d=60:c=pink",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "128k",
                ]);
            }
            assert!(make.arg(&file).status().unwrap().success());
            let len = std::fs::metadata(&file).unwrap().len();
            let build = |early: bool| {
                let far = Arc::new(AtomicU64::new(0));
                let f = Far(File::open(&file).unwrap(), far.clone());
                let d: Box<dyn Source<Item = f32> + Send> = if early {
                    Box::new(
                        Decoder::builder()
                            .with_data(Early::new(f, len).unwrap())
                            .with_byte_len(len)
                            .with_hint("m4a")
                            .build()
                            .unwrap(),
                    )
                } else {
                    Box::new(Decoder::builder().with_data(f).with_byte_len(len).with_hint("m4a").build().unwrap())
                };
                (d, far)
            };
            let ((mut a, near), (mut b, all)) = (build(true), build(false));
            println!(
                "{flags:?}: of {len} bytes, {} before and {} now; {:?}",
                all.load(Relaxed),
                near.load(Relaxed),
                a.total_duration()
            );
            if flags.contains("empty_moov") || flags.contains("dash") {
                assert!(near.load(Relaxed) < len / 3 && all.load(Relaxed) > len / 2);
            }
            assert_eq!(a.total_duration(), b.total_duration());
            for to in [None, Some(40), Some(5)] {
                if let Some(s) = to {
                    a.try_seek(Duration::from_secs(s)).unwrap();
                    b.try_seek(Duration::from_secs(s)).unwrap();
                }
                let (x, y): (Vec<f32>, Vec<f32>) =
                    (a.by_ref().take(1_000_000).collect(), b.by_ref().take(1_000_000).collect());
                assert!(x.len() > 200_000 && x == y, "{flags:?} {to:?}: {} {}", x.len(), y.len());
            }
            assert!(a.eq(b), "to the end");
        }
        std::fs::remove_file(file).unwrap();
    }
}
