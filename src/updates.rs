//! New versions of TeleMusic. Once a day the project's releases on GitHub are looked at; a newer one
//! is offered in a box with what's new in it. If the user says so, its installer is downloaded,
//! held against the checksum GitHub publishes for it, and run; it closes and reopens the app.
//! Nothing is downloaded or run without that yes.
use crate::{Core, web};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const RELEASES: &str = "https://api.github.com/repos/abn3li/TeleMusic-PC/releases?per_page=20";
/// Pages and files are taken from the project's own releases only.
const PAGE: &str = "https://github.com/abn3li/TeleMusic-PC/releases/";
const NOW: &str = env!("CARGO_PKG_VERSION");
const DAY: i64 = 24 * 3600 * 1000;
const MOST: u64 = 300 << 20;
/// A download that stands still this long has failed.
const STALL: Duration = Duration::from_secs(45);

/// A release that can be offered.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Update {
    version: String,
    page: String,
    notes: String,
    file: String,
    size: u64,
    /// SHA-256, in hex.
    sum: String,
}

#[derive(Default)]
pub struct State {
    found: Option<Update>,
    download: Option<tokio::task::AbortHandle>,
}

/// Where releases are listed, and what every link must start with. A debug build can be shown a stand-in.
fn places() -> (String, String) {
    #[cfg(debug_assertions)]
    if let Ok(s) = std::env::var("TELEMUSIC_UPDATES") {
        return (format!("{s}/list"), format!("{s}/"));
    }
    (RELEASES.into(), PAGE.into())
}

/// "0.9.0-beta.2" as numbers that compare the right way: a beta comes before its final version.
fn number(v: &str) -> Option<[u32; 4]> {
    let (main, beta) = match v.split_once("-beta.") {
        Some((m, b)) => (m, b.parse().ok()?),
        None => (v, u32::MAX),
    };
    let mut p = main.split('.').map(|p| p.parse::<u32>().ok());
    let all = [p.next()??, p.next()??, p.next()??, beta];
    p.next().is_none().then_some(all)
}

/// A release's text without its Markdown.
fn plain(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(str::trim_end) {
        // What comes after a rule is about the files, not the app.
        if line.trim() == "---" {
            break;
        }
        let bare = line.trim_start().trim_start_matches('#').trim_start();
        let mut line = match bare.strip_prefix("- ").or(bare.strip_prefix("* ")) {
            Some(item) => format!("•  {item}"),
            None => bare.to_owned(),
        };
        // [words](link)
        while let Some((before, rest)) = line.split_once('[')
            && let Some((words, rest)) = rest.split_once("](")
            && let Some((_, after)) = rest.split_once(')')
        {
            line = format!("{before}{words}{after}");
        }
        // One empty line is enough between two parts.
        if !line.is_empty() || !out.ends_with("\n\n") {
            out += &line.replace("**", "").replace('`', "");
            out.push('\n');
        }
    }
    out.trim().chars().take(3000).collect()
}

/// The newest release above `now` that has an installer. Betas are for those who have a beta.
fn newest(list: &Value, now: &str, from: &str) -> Option<Update> {
    let mine = number(now)?;
    let beta = mine[3] != u32::MAX;
    let found = list.as_array()?.iter().filter_map(|r| {
        let version = r["tag_name"].as_str()?.strip_prefix('v')?;
        let n = number(version)?;
        let page = r["html_url"].as_str().filter(|u| u.starts_with(from))?;
        if r["draft"] == true || n <= mine || !beta && (r["prerelease"] == true || n[3] != u32::MAX) {
            return None;
        }
        let name = format!("TeleMusic-Setup-{version}.exe");
        let a = r["assets"].as_array()?.iter().find(|a| a["name"] == name.as_str())?;
        let sum = a["digest"].as_str()?.strip_prefix("sha256:")?.to_lowercase();
        let update = Update {
            version: version.to_owned(),
            page: page.to_owned(),
            notes: plain(r["body"].as_str().unwrap_or_default()),
            file: a["browser_download_url"].as_str().filter(|u| u.starts_with(from))?.to_owned(),
            size: a["size"].as_u64().filter(|s| (1..=MOST).contains(s))?,
            sum,
        };
        (update.sum.len() == 64 && update.sum.bytes().all(|b| b.is_ascii_hexdigit())).then_some((n, update))
    });
    found.max_by_key(|f| f.0).map(|f| f.1)
}

async fn ask(http: reqwest::Client) -> Result<Option<Update>> {
    let (list, from) = places();
    let r = http.get(list).header("User-Agent", "TeleMusic-PC").timeout(Duration::from_secs(20)).send().await?;
    // No releases yet, or none to be seen.
    if r.status() == 404 {
        return Ok(None);
    }
    let list = web::read(r.error_for_status()?, 8 << 20).await?;
    Ok(newest(&serde_json::from_slice(&list)?, NOW, &from))
}

/// Brings the installer. It gets its name only once it's whole and is what was published.
async fn bring(http: reqwest::Client, u: Update, folder: PathBuf, say: impl Fn(f32)) -> Result<PathBuf> {
    // From an earlier try.
    _ = tokio::fs::remove_dir_all(&folder).await;
    tokio::fs::create_dir_all(&folder).await?;
    let part = folder.join("setup.part");
    let mut out = tokio::fs::File::create(&part).await?;
    let mut answer = tokio::time::timeout(STALL, http.get(&u.file).header("User-Agent", "TeleMusic-PC").send())
        .await
        .context("GitHub isn't answering")??
        .error_for_status()?;
    let (mut hash, mut got) = (Sha256::new(), 0u64);
    while let Some(piece) = tokio::time::timeout(STALL, answer.chunk()).await.context("The download stopped")?? {
        got += piece.len() as u64;
        if got > u.size {
            bail!("The file isn't the one that was published");
        }
        hash.update(&piece);
        out.write_all(&piece).await?;
        say(got as f32 / u.size as f32);
    }
    out.sync_all().await?;
    drop(out);
    let sum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != u.size || sum != u.sum {
        _ = tokio::fs::remove_file(part).await;
        bail!("The file isn't the one that was published");
    }
    let setup = folder.join(format!("TeleMusic-Setup-{}.exe", u.version));
    tokio::fs::rename(part, &setup).await?;
    Ok(setup)
}

/// Whether this copy came from the installer, whose uninstaller stands beside it. Another one can't be
/// replaced by it.
fn installed() -> bool {
    if cfg!(debug_assertions) {
        return std::env::var("TELEMUSIC_UPDATES").is_ok();
    }
    std::env::current_exe().is_ok_and(|e| e.with_file_name("unins000.exe").is_file())
}

/// The installer waits for this app to close, and opens the new one.
fn run(setup: &Path) -> std::io::Result<()> {
    let mut command = std::process::Command::new(setup);
    command.args(["/SILENT", "/NORESTART", "/CLOSEAPPLICATIONS", "/UPDATE=1"]);
    #[cfg(debug_assertions)]
    command.args(std::env::var("TELEMUSIC_UPDATE_ARGS").unwrap_or_default().split('|').filter(|a| !a.is_empty()));
    command.spawn().map(|_| ())
}

impl Core {
    fn update_folder(&self) -> PathBuf {
        self.data.join("update")
    }

    pub fn open_updates(&mut self) {
        // The installer of the version now running.
        _ = std::fs::remove_dir_all(self.update_folder());
        self.app().set_update_here(installed());
        self.look_for_update();
    }

    /// Once a day; what was found earlier still stands, until that version is installed.
    fn look_for_update(&mut self) {
        let wanted = self.on("updates", true);
        self.app().set_updates(wanted);
        if !wanted {
            return self.show_update(None);
        }
        let from = places().1;
        let kept = self.db.setting("update_found").and_then(|v| serde_json::from_str::<Update>(&v).ok());
        self.show_update(kept.filter(|u| number(&u.version) > number(NOW) && u.file.starts_with(&from)));
        let last: i64 = self.db.setting("update_checked").and_then(|v| v.parse().ok()).unwrap_or(0);
        // A clock that was set back doesn't stop the looking.
        if !self.offline && !(0..DAY).contains(&(crate::db::now() - last)) {
            self.ask_for_update(false);
        } else {
            self.offer_update();
        }
    }

    /// `now`: the user pressed the button and waits for the answer.
    fn ask_for_update(&mut self, now: bool) {
        if self.offline {
            return self.toast("Offline Mode is on");
        }
        if now {
            self.app().set_update_state("looking".into());
        }
        let http = self.http.clone();
        self.spawn(ask(http), move |c, r| {
            if c.app().get_update_state() == "looking" {
                c.app().set_update_state("".into());
            }
            match r {
                Ok(found) => {
                    _ = c.db.set_setting("update_checked", &crate::db::now().to_string());
                    let kept = found.as_ref().and_then(|u| serde_json::to_string(u).ok()).unwrap_or_default();
                    _ = c.db.set_setting("update_found", &kept);
                    c.show_update(found);
                    if !now {
                        c.offer_update();
                    } else if c.updates.found.is_some() {
                        c.app().set_dialog("update".into());
                    } else {
                        c.toast("You have the newest TeleMusic");
                    }
                }
                Err(_) if now => c.toast("Couldn't reach GitHub"),
                Err(_) => c.offer_update(),
            }
        });
    }

    fn show_update(&mut self, found: Option<Update>) {
        let u = found.clone().unwrap_or_default();
        self.updates.found = found;
        let app = self.app();
        app.set_update_version(u.version.into());
        app.set_update_page(u.page.into());
        app.set_update_notes(u.notes.into());
        app.set_update_size(format!("{:.0} MB", u.size as f64 / 1e6).into());
    }

    /// Opens the box by itself, unless this version was skipped or put off today, or another box is open.
    fn offer_update(&mut self) {
        let Some(u) = &self.updates.found else { return };
        let later: i64 = self.db.setting("update_later").and_then(|v| v.parse().ok()).unwrap_or(0);
        let skipped = self.db.setting("update_skip").as_deref() == Some(u.version.as_str());
        let put_off = (0..DAY).contains(&(crate::db::now() - later));
        if !skipped && !put_off && self.app().get_dialog() == "" {
            self.app().set_dialog("update".into());
        }
    }

    fn update_now(&mut self) {
        let Some(u) = self.updates.found.clone().filter(|_| self.updates.download.is_none()) else { return };
        if !installed() {
            self.app().set_dialog("".into());
            return self.app().invoke_open_link(u.page.into());
        }
        if self.offline {
            return self.app().set_update_error("Offline Mode is on.".into());
        }
        let app = self.app();
        app.set_update_error("".into());
        app.set_update_progress(0.0);
        app.set_update_state("downloading".into());
        let (http, folder) = (self.http.clone(), self.update_folder());
        let task = self.rt.spawn(async move {
            let shown = std::sync::atomic::AtomicU32::new(0);
            let say = |k: f32| {
                let percent = (k * 100.0) as u32;
                if shown.swap(percent, std::sync::atomic::Ordering::Relaxed) != percent {
                    crate::on_ui(move |c| c.app().set_update_progress(k));
                }
            };
            let r = bring(http, u, folder, say).await;
            crate::on_ui(move |c| c.update_arrived(r));
        });
        self.updates.download = Some(task.abort_handle());
    }

    fn update_arrived(&mut self, r: Result<PathBuf>) {
        // Cancelled as the last of it came.
        if self.updates.download.take().is_none() {
            return;
        }
        let ran = r.and_then(|setup| run(&setup).context("The installer couldn't be started"));
        match ran {
            Ok(()) => {
                self.app().set_update_state("installing".into());
                _ = slint::quit_event_loop();
            }
            Err(e) => {
                self.app().set_update_state("".into());
                self.app().set_update_error(format!("The update didn't work: {e:#}. Nothing was changed.").into());
            }
        }
    }

    /// Closing the box stops the download too.
    fn update_later(&mut self) {
        if let Some(d) = self.updates.download.take() {
            d.abort();
        }
        self.app().set_update_state("".into());
        self.app().set_update_error("".into());
        _ = self.db.set_setting("update_later", &crate::db::now().to_string());
    }
}

pub fn connect(ui: &crate::MainWindow) {
    use crate::with;
    let app = ui.global::<crate::App>();
    app.on_set_updates(|on| {
        with(|c| {
            c.keep("updates", on);
            c.look_for_update();
        });
    });
    app.on_update_look(|| _ = with(|c| c.ask_for_update(true)));
    // Opens a link of its own accord, so `Core` must be free by then.
    app.on_update_now(|| _ = slint::invoke_from_event_loop(|| _ = with(|c| c.update_now())));
    app.on_update_later(|| _ = with(|c| c.update_later()));
    app.on_update_skip(|| {
        with(|c| {
            _ = c.db.set_setting("update_skip", &c.app().get_update_version());
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::AsyncReadExt;

    fn release(tag: &str, more: Value) -> Value {
        let v = tag.trim_start_matches('v');
        let mut r = json!({"tag_name": tag, "draft": false, "prerelease": tag.contains("beta"), "html_url": format!("{PAGE}tag/{tag}"),
            "body": "x", "assets": [{"name": format!("TeleMusic-Setup-{v}.exe"), "size": 9, "digest": format!("sha256:{}", "A".repeat(64)),
            "browser_download_url": format!("{PAGE}download/{tag}/TeleMusic-Setup-{v}.exe")}]});
        for (k, v) in more.as_object().into_iter().flatten() {
            r[k] = v.clone();
        }
        r
    }

    #[test]
    fn finds_the_newest() {
        let none = || json!({});
        let list = json!([
            release("v0.9.0", none()),
            release("v0.10.0", none()),
            release("v0.11.0-beta.2", none()),
            release("v9.0.0", json!({"draft": true})),
            release("vx", none()),
            release("pc", none())
        ]);
        let find = |now: &str| newest(&list, now, PAGE).map(|u| u.version);
        assert_eq!(find("0.8.0").as_deref(), Some("0.10.0"));
        assert_eq!(find("0.10.0"), None);
        assert_eq!(find("0.9.0-beta.1").as_deref(), Some("0.11.0-beta.2"));
        assert_eq!(find("0.11.0-beta.2"), None);
        assert!(number("0.9.0-beta.2") < number("0.9.0-beta.10") && number("0.9.0-beta.10") < number("0.9.0"));
        assert_eq!((number("1.2"), number("1.2.3.4"), number("1.2.3-rc.1")), (None, None, None));
        assert_eq!(newest(&Value::Null, "0.6.0", PAGE), None);
        assert_eq!(newest(&list, "0.8.0", PAGE).unwrap().sum, "a".repeat(64));
    }

    #[test]
    fn offers_only_its_own_files() {
        let bad = [
            json!({"html_url": "https://evil.example/"}),
            json!({"assets": []}),
            json!({"assets": [{"name": "TeleMusic-Setup-1.0.0.exe", "size": 9, "digest": null, "browser_download_url": format!("{PAGE}x")}]}),
            json!({"assets": [{"name": "TeleMusic-Setup-1.0.0.exe", "size": 9, "digest": format!("sha256:{}", "a".repeat(64)), "browser_download_url": "https://evil.example/x.exe"}]}),
            json!({"assets": [{"name": "TeleMusic-Setup-1.0.0.exe", "size": MOST + 1, "digest": format!("sha256:{}", "a".repeat(64)), "browser_download_url": format!("{PAGE}x")}]}),
        ];
        assert!(newest(&json!([release("v1.0.0", json!({}))]), "0.6.0", PAGE).is_some());
        for b in bad {
            assert_eq!(newest(&json!([release("v1.0.0", b.clone())]), "0.6.0", PAGE), None, "{b}");
        }
    }

    #[test]
    fn notes_read_as_text() {
        let t = "## New\n\n- **Fast** `x` and [this](https://a.b/c)\n* two\n\n\n\nEnd\n---\nchecksums";
        assert_eq!(plain(t), "New\n\n•  Fast x and this\n•  two\n\nEnd");
    }

    #[tokio::test]
    async fn only_the_published_file_is_kept() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let file = format!("http://{}/setup.exe", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                _ = s.read(&mut [0; 1024]).await;
                _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabc").await;
            }
        });
        let folder = std::env::temp_dir().join(format!("telemusic-update-{}", std::process::id()));
        let good = Update {
            version: "1.0.0".into(),
            file,
            size: 3,
            sum: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            ..Default::default()
        };
        let go = |u: Update| bring(reqwest::Client::new(), u, folder.clone(), |_| ());
        assert_eq!(std::fs::read(go(good.clone()).await.unwrap()).unwrap(), b"abc");
        for bad in [
            Update { sum: "0".repeat(64), ..good.clone() },
            Update { size: 2, ..good.clone() },
            Update { size: 4, ..good.clone() },
        ] {
            assert!(go(bad).await.is_err());
            assert!(!folder.join("TeleMusic-Setup-1.0.0.exe").exists());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
