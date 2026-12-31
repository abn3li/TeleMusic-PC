//! Cover pictures, kept in memory at the sizes they're drawn and loaded when first asked for.
use crate::art;
use slint::Image;
use std::{cell::RefCell, collections::HashMap, path::Path, time::Duration};

const AGAIN: Duration = Duration::from_secs(60);
const MOST_TRIES: u8 = 5;

#[derive(Default)]
pub struct ArtCache {
    pub images: HashMap<(String, u32), Option<(Image, u64)>>,
    /// The covers' own colours.
    pub shades: HashMap<String, (u8, u8, u8)>,
    /// How often each cover failed to come.
    pub tries: HashMap<String, u8>,
    pub clock: u64,
    pub version: i32,
    pub dirty: bool,
    pub offline: bool,
}

thread_local! {
    // Apart from Core: Slint asks for covers while it draws, whatever Core is doing.
    pub static ART: RefCell<ArtCache> = RefCell::default();
}

pub fn on_disk(url: &str, dir: &Path) -> bool {
    !url.starts_with("http") || art::kept(dir, url).is_file()
}

/// The cover if it's ready; otherwise an empty picture, and a load that redraws when done.
pub fn cover_for(url: &str, size: u32, http: &reqwest::Client, dir: &Path, rt: &tokio::runtime::Handle) -> Image {
    const KEPT: usize = 600;
    let key = (url.to_owned(), size);
    let missing = ART.with_borrow_mut(|a| {
        a.clock += 1;
        let clock = a.clock;
        if a.images.len() > KEPT {
            let mut ages: Vec<u64> = a.images.values().flatten().map(|v| v.1).collect();
            ages.sort_unstable();
            let old = ages.get(ages.len() / 3).copied().unwrap_or(0);
            a.images.retain(|_, v| v.as_ref().is_none_or(|v| v.1 > old));
        }
        match a.images.get_mut(&key) {
            Some(Some((image, used))) => {
                *used = clock;
                Err(image.clone())
            }
            Some(None) => Err(Image::default()),
            None if a.offline && !on_disk(&key.0, dir) => Err(Image::default()),
            None => {
                a.images.insert(key.clone(), None);
                Ok(())
            }
        }
    });
    if let Err(ready) = missing {
        return ready;
    }
    let (http, dir) = (http.clone(), dir.to_owned());
    rt.spawn(async move {
        let Ok(p) = art::load(&http, &dir, &key.0, key.1).await else {
            // The network may be back in a minute; a cover that's gone isn't asked for forever.
            tokio::time::sleep(AGAIN).await;
            _ = slint::invoke_from_event_loop(move || {
                ART.with_borrow_mut(|a| {
                    let tries = a.tries.entry(key.0.clone()).or_default();
                    *tries += 1;
                    if *tries <= MOST_TRIES {
                        a.images.remove(&key);
                        a.dirty = true;
                    }
                })
            });
            return;
        };
        {
            let shade = art::shade(&p);
            _ = slint::invoke_from_event_loop(move || {
                ART.with_borrow_mut(|a| {
                    let clock = a.clock;
                    a.shades.insert(key.0.clone(), shade);
                    a.images.insert(key, Some((Image::from_rgba8(p), clock)));
                    a.dirty = true;
                })
            });
        }
    });
    Image::default()
}
