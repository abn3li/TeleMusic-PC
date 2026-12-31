//! The two helpers YouTube songs need, fetched on first use and kept fresh: yt-dlp, which finds a
//! song's audio link, and QuickJS, which yt-dlp runs YouTube's own scripts with when the quick way
//! fails. Each must match its published checksum before it's ever run.
use crate::on_ui;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, SystemTime},
};
use tokio::sync::Mutex;

const YT_DLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const QUICKJS: &str = "https://github.com/quickjs-ng/quickjs/releases/download/v0.19.0/qjs-windows-x86_64.exe";
const QUICKJS_SUM: &str = "b1315b129faab4fd7fa466946289f33446917476e86cbb5ad523124318e6628c";
const DAY: Duration = Duration::from_secs(24 * 3600);
const HOUR: Duration = Duration::from_secs(3600);

static FOLDER: OnceLock<PathBuf> = OnceLock::new();
/// One download at a time; the songs waiting for it share its result.
static BUSY: Mutex<()> = Mutex::const_new(());

pub fn keep_in(folder: PathBuf) {
    // What was replaced while it ran.
    for f in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        if f.path().extension().is_some_and(|e| e == "old" || e == "part") {
            _ = std::fs::remove_file(f.path());
        }
    }
    _ = FOLDER.set(folder);
}

fn folder() -> Result<&'static Path> {
    FOLDER.get().map(PathBuf::as_path).context("No folder for yt-dlp")
}

fn sum(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The checksum of a file in a "sum  name" list.
fn listed(list: &str, name: &str) -> Option<String> {
    let rows = list.lines().filter_map(|l| l.split_once(char::is_whitespace));
    rows.map(|(s, n)| (s, n.trim().trim_start_matches('*')))
        .find(|(s, n)| *n == name && s.len() == 64)
        .map(|(s, _)| s.to_lowercase())
}

async fn get(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let r = http.get(url).timeout(Duration::from_secs(300)).send().await?.error_for_status()?;
    Ok(r.bytes().await?.to_vec())
}

async fn fetch(http: &reqwest::Client, url: &str, wanted: &str, to: &Path) -> Result<()> {
    let bytes = get(http, url).await?;
    if sum(&bytes) != wanted {
        bail!("what arrived isn't what was published");
    }
    tokio::fs::create_dir_all(to.parent().context("No folder")?).await?;
    let part = to.with_extension("part");
    tokio::fs::write(&part, bytes).await?;
    // Windows won't overwrite a program that's running, but lets it be renamed.
    if to.exists() {
        let old = to.with_extension("old");
        _ = tokio::fs::remove_file(&old).await;
        tokio::fs::rename(to, old).await?;
    }
    Ok(tokio::fs::rename(part, to).await?)
}

fn age(of: &Path) -> Duration {
    std::fs::metadata(of)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(Duration::MAX)
}

/// Whether a newer yt-dlp was put in place.
async fn refresh(http: &reqwest::Client, exe: &Path, checked: &Path) -> Result<bool> {
    let list = String::from_utf8(get(http, &format!("{YT_DLP}/SHA2-256SUMS")).await?)?;
    let wanted = listed(&list, "yt-dlp.exe").context("yt-dlp's list of files has changed")?;
    let have = tokio::fs::read(exe).await.ok().map(|b| sum(&b));
    let new = have.as_ref() != Some(&wanted);
    if new {
        fetch(http, &format!("{YT_DLP}/yt-dlp.exe"), &wanted, exe).await?;
    }
    tokio::fs::write(checked, "").await?;
    Ok(new)
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

/// yt-dlp, downloaded if this PC has none. Looks for a newer one once a day, without waiting.
pub async fn yt_dlp(http: &reqwest::Client) -> Result<PathBuf> {
    let (exe, checked) = (folder()?.join("yt-dlp.exe"), folder()?.join("checked"));
    let _one = BUSY.lock().await;
    if exe.is_file() {
        if age(&checked) > DAY {
            // Marked first: a PC that's offline shouldn't try again with every song.
            _ = std::fs::write(&checked, "");
            let http = http.clone();
            tokio::spawn(async move {
                let _one = BUSY.lock().await;
                _ = refresh(&http, &exe, &checked).await;
            });
            return Ok(folder()?.join("yt-dlp.exe"));
        }
        return Ok(exe);
    }
    on_ui(|c| c.toast("Setting up YouTube playback. This happens once."));
    match refresh(http, &exe, &checked).await {
        Ok(_) => Ok(exe),
        Err(e) => {
            on_path("yt-dlp.exe").with_context(|| format!("Couldn't download yt-dlp, which YouTube songs need: {e:#}"))
        }
    }
}

/// Whether it's the copy checked here. Only that one is given the account's cookies.
pub fn is_own(exe: &Path) -> bool {
    folder().is_ok_and(|f| exe.starts_with(f))
}

/// After a song failed: YouTube may have changed, and yt-dlp with it. True if there was a newer one.
pub async fn newer(http: &reqwest::Client) -> bool {
    let Ok(folder) = folder() else { return false };
    let (exe, checked) = (folder.join("yt-dlp.exe"), folder.join("checked"));
    let _one = BUSY.lock().await;
    age(&checked) > HOUR && refresh(http, &exe, &checked).await.unwrap_or(false)
}

pub async fn quickjs(http: &reqwest::Client) -> Result<PathBuf> {
    let exe = folder()?.join("qjs.exe");
    let _one = BUSY.lock().await;
    if !exe.is_file() {
        fetch(http, QUICKJS, QUICKJS_SUM, &exe).await?;
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list_of_sums() {
        let a = "A".repeat(64);
        let list = format!("{}  yt-dlp\n{a}  yt-dlp.exe\n{}  yt-dlp_x86.exe\n", "b".repeat(64), "c".repeat(64));
        assert_eq!(listed(&list, "yt-dlp.exe"), Some("a".repeat(64)));
        assert_eq!(listed(&format!("{a} *yt-dlp.exe"), "yt-dlp.exe"), Some("a".repeat(64)));
        assert_eq!(listed("abc  yt-dlp.exe", "yt-dlp.exe"), None);
        assert_eq!(sum(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    // Downloads both from GitHub: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_fetches_checks_and_replaces() {
        let dir = std::env::temp_dir().join(format!("telemusic-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let http = reqwest::Client::new();
        let exe = dir.join("yt-dlp.exe");
        std::fs::write(&exe, "an old one").unwrap();
        assert!(refresh(&http, &exe, &dir.join("checked")).await.unwrap());
        assert!(!refresh(&http, &exe, &dir.join("checked")).await.unwrap());
        let js = dir.join("qjs.exe");
        assert!(fetch(&http, QUICKJS, &"0".repeat(64), &js).await.is_err() && !js.exists());
        fetch(&http, QUICKJS, QUICKJS_SUM, &js).await.unwrap();
        let out = std::process::Command::new(&exe).arg("--version").output().unwrap();
        println!("yt-dlp {}", String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
