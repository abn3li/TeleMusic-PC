//! Covers: fetched once, kept on disk, and shrunk to the size shown.
use crate::{db::Song, web};
use anyhow::{Context, Result};
use serde_json::Value;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    time::Duration,
};

/// The biggest cover fetched, in bytes.
const MOST: usize = 20 << 20;

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// From this size on a cover isn't stretched: how big it comes says how good it is.
const LARGE: u32 = 900;
/// Before an address: the cover's colours only, blurred.
const SOFT: &str = "soft:";

pub async fn load(http: &reqwest::Client, cache: &Path, url: &str, size: u32) -> Result<Pixels> {
    if let Some(url) = url.strip_prefix(SOFT) {
        let small = Box::pin(load(http, cache, url, 64)).await?;
        return tokio::task::spawn_blocking(move || soft(&small).context("not a picture")).await?;
    }
    // Google has its covers in larger sizes than the lists are given.
    if size >= LARGE
        && let Some((base, _)) = url.rsplit_once("=w544-h544")
        && let Ok(p) = Box::pin(load(http, cache, &format!("{base}=w1200-h1200-l90-rj"), size)).await
    {
        return Ok(p);
    }
    let bytes = if let Some(path) = url.strip_prefix("tag:") {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || embedded(Path::new(&path))).await??
    } else if let Some(path) = url.strip_prefix("file:") {
        tokio::fs::read(path).await?
    } else {
        let file = kept(cache, url);
        match tokio::fs::read(&file).await {
            Ok(b) => b,
            Err(_) => {
                let b = web::get(http, web::outside(url)?, MOST, Duration::from_secs(20)).await?;
                _ = tokio::fs::write(&file, &b).await;
                b
            }
        }
    };
    tokio::task::spawn_blocking(move || {
        let picture = open(bytes)?;
        // Cut to a square: video covers are wide.
        let side = picture.width().min(picture.height());
        let square = picture.crop_imm((picture.width() - side) / 2, (picture.height() - side) / 2, side, side);
        let size = if size >= LARGE { size.min(side) } else { size };
        Ok(pixels(square.resize_exact(size, size, image::imageops::FilterType::Triangle).to_rgba8()))
    })
    .await?
}

/// Reads a picture. A small file can claim to be a huge one, which would take all the memory.
fn open(bytes: Vec<u8>) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(12_000), Some(12_000));
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// Where a cover from the internet is kept.
pub fn kept(cache: &Path, url: &str) -> std::path::PathBuf {
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    cache.join(format!("{:016x}", h.finish()))
}

fn pixels(p: image::RgbaImage) -> Pixels {
    SharedPixelBuffer::clone_from_slice(p.as_raw(), p.width(), p.height())
}

/// The cover blurred until only its colours are left.
fn soft(cover: &Pixels) -> Option<Pixels> {
    let p = image::RgbaImage::from_raw(cover.width(), cover.height(), cover.as_bytes().to_vec())?;
    let soft = image::imageops::blur(&p, 6.0);
    Some(pixels(image::imageops::resize(&soft, 512, 512, image::imageops::FilterType::CatmullRom)))
}

/// A soft, darkened picture in the cover's colours, for behind the player.
pub fn backdrop(cover: &Pixels) -> Option<Pixels> {
    let p = image::RgbaImage::from_raw(cover.width(), cover.height(), cover.as_bytes().to_vec())?;
    let small = image::imageops::resize(&p, 48, 48, image::imageops::FilterType::Triangle);
    let mut soft = image::imageops::blur(&small, 7.0);
    for px in soft.pixels_mut() {
        for c in &mut px.0[..3] {
            *c = (*c as f32 * 0.55) as u8;
        }
    }
    Some(pixels(image::imageops::resize(&soft, 256, 256, image::imageops::FilterType::CatmullRom)))
}

/// The cover's own colour, for washes behind pages: its liveliest pixels, never too bright or dark.
pub fn tint(cover: &Pixels) -> (u8, u8, u8) {
    let (mut sum, mut weight) = ([0f32; 3], 0f32);
    for px in cover.as_slice().iter().step_by(7) {
        let c = [px.r as f32, px.g as f32, px.b as f32];
        let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let w = 0.02 + (hi - lo) / 255.0 * (hi / 255.0);
        for i in 0..3 {
            sum[i] += c[i] * w;
        }
        weight += w;
    }
    let c = sum.map(|v| v / weight.max(0.001));
    let hi = c[0].max(c[1]).max(c[2]).max(1.0);
    let k = hi.clamp(90.0, 190.0) / hi;
    ((c[0] * k) as u8, (c[1] * k) as u8, (c[2] * k) as u8)
}

/// The cover's colour as it is, for a spine on the shelf: light covers stay light.
pub fn shade(cover: &Pixels) -> (u8, u8, u8) {
    let (mut sum, mut weight) = ([0f32; 3], 0f32);
    for px in cover.as_slice().iter().step_by(3) {
        let c = [px.r as f32, px.g as f32, px.b as f32];
        let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let w = 0.25 + (hi - lo) / 255.0;
        for i in 0..3 {
            sum[i] += c[i] * w;
        }
        weight += w;
    }
    let c = sum.map(|v| v / weight.max(0.001));
    // The average of a picture is duller than the picture.
    let mid = (c[0] + c[1] + c[2]) / 3.0;
    let [r, g, b] = c.map(|v| (mid + (v - mid) * 1.45).clamp(28.0, 244.0) as u8);
    (r, g, b)
}

/// Covers to choose from, by name: Deezer's, then Apple's.
pub async fn choices(http: &reqwest::Client, words: &str) -> Result<Vec<String>> {
    let get = |url: &str, q: Vec<(&str, &str)>| http.get(url).query(&q).timeout(Duration::from_secs(15)).send();
    let (a, b) = tokio::join!(
        get("https://api.deezer.com/search", vec![("q", words), ("limit", "12")]),
        get(
            "https://itunes.apple.com/search",
            vec![("term", words), ("media", "music"), ("entity", "song"), ("limit", "12")]
        )
    );
    if let (Err(e), Err(_)) = (&a, &b) {
        anyhow::bail!("{e}");
    }
    let mut out: Vec<String> = vec![];
    if let Ok(r) = a {
        let v: Value = r.json().await.unwrap_or_default();
        out.extend(
            v["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["album"]["cover_xl"].as_str().map(str::to_owned)),
        );
    }
    if let Ok(r) = b {
        // Apple sends JSON under another content type.
        let v: Value = serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or_default();
        out.extend(
            v["results"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| Some(t["artworkUrl100"].as_str()?.replace("100x100", "600x600"))),
        );
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|u| seen.insert(u.clone()));
    Ok(out)
}

fn embedded(path: &Path) -> Result<Vec<u8>> {
    use lofty::file::TaggedFileExt;
    let file = lofty::read_from_path(path)?;
    let tag = file.primary_tag().or(file.first_tag()).context("no tags")?;
    Ok(tag.pictures().first().context("no picture")?.data().to_vec())
}

/// The song's cover and album from Deezer, or empty when nothing there is clearly the same song.
pub async fn look_up(http: &reqwest::Client, song: &Song) -> Result<(String, String)> {
    let title = crate::lyrics::clean(&song.title);
    let query = if song.artist == "Unknown artist" { title.clone() } else { format!("{} {title}", song.artist) };
    let r: Value = http
        .get("https://api.deezer.com/search")
        .query(&[("q", query.as_str()), ("limit", "10")])
        .timeout(Duration::from_secs(15))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    // Deezer answers "too many requests" with a 200.
    if !r["error"].is_null() {
        anyhow::bail!("Deezer: {}", r["error"]["message"]);
    }
    let hit = r["data"].as_array().into_iter().flatten().find(|t| same(&title, song, t));
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Ok(hit.map(|t| (text(&t["album"]["cover_big"]), text(&t["album"]["title"]))).unwrap_or_default())
}

fn same(title: &str, song: &Song, hit: &Value) -> bool {
    let plain = |s: &str| crate::db::fold(s).chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (a, b) = (plain(title), plain(&crate::lyrics::clean(hit["title"].as_str().unwrap_or_default())));
    let (x, y) = (plain(&song.artist), plain(hit["artist"]["name"].as_str().unwrap_or_default()));
    if a.is_empty() || b.is_empty() || y.is_empty() || a != b {
        return false;
    }
    let near = (hit["duration"].as_i64().unwrap_or(0) - song.duration).abs() <= 5;
    // With no artist to go by, the length has to agree.
    if song.artist == "Unknown artist" { near } else { x.contains(&y) || y.contains(&x) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tint_follows_the_colour() {
        let of = |c: [u8; 4]| tint(&pixels(image::RgbaImage::from_pixel(16, 16, image::Rgba(c))));
        let (r, g, b) = of([255, 20, 20, 255]);
        assert!(r > 150 && g < 60 && b < 60);
        assert!(of([0, 0, 0, 255]).0 < 100);
        let on_shelf = |c: [u8; 4]| shade(&pixels(image::RgbaImage::from_pixel(16, 16, image::Rgba(c))));
        assert_eq!((on_shelf([255; 4]), on_shelf([0, 0, 0, 255])), ((244, 244, 244), (28, 28, 28)));
    }
    // Asks Deezer and Apple: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_cover_choices() {
        let c = choices(&reqwest::Client::new(), "Joji Glimpse of Us").await.unwrap();
        println!("{c:?}");
        assert!(c.len() > 3 && c.iter().any(|u| u.contains("dzcdn")) && c.iter().any(|u| u.contains("mzstatic")));
    }
}
