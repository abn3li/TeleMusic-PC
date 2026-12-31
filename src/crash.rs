//! When a mistake in the app closes it: notes what happened, opens the app again, and shows the note
//! there. Nothing is sent anywhere.
use crate::{App, with};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// One that falls sooner than this isn't opened again by itself, or it could go on forever.
const STEADY: Duration = Duration::from_secs(20);

fn note(data: &Path) -> PathBuf {
    data.join("crash.txt")
}

/// The last two parts of a path in the source: the whole would name folders of whoever built it.
fn place(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    parts[parts.len().saturating_sub(2)..].join("/")
}

/// From here on a fall leaves a note, and the app opens again.
pub fn guard(data: &Path) {
    let from = Instant::now();
    let file = note(data);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        usual(p);
        // Other threads fail alone; only this one takes the window with it.
        if std::thread::current().name() != Some("main") {
            return;
        }
        let why = p.payload();
        let why = why.downcast_ref::<&str>().map(|s| s.to_string()).or(why.downcast_ref::<String>().cloned());
        let at = p.location().map(|l| format!("{}:{}", place(l.file()), l.line())).unwrap_or_default();
        let text = format!(
            "TeleMusic {} for Windows\nat {at}\nafter {} s\n{}",
            env!("CARGO_PKG_VERSION"),
            from.elapsed().as_secs(),
            why.unwrap_or_default()
        );
        _ = std::fs::write(&file, text);
        if from.elapsed() > STEADY
            && let Ok(exe) = std::env::current_exe()
        {
            _ = std::process::Command::new(exe).spawn();
        }
        leave()
    }));
}

/// At once: a window half taken apart hangs in place of closing.
fn leave() -> ! {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        _ = TerminateProcess(GetCurrentProcess(), 101);
    }
    std::process::exit(101)
}

/// What the last run left behind, once.
pub fn last(data: &Path) -> Option<String> {
    let text = std::fs::read_to_string(note(data)).ok()?;
    _ = std::fs::remove_file(note(data));
    Some(text)
}

pub fn connect(app: &App) {
    app.on_crash_copy(|| {
        with(|c| {
            let text = c.app().get_crash_text().to_string();
            let done = arboard::Clipboard::new().and_then(|mut b| b.set_text(text));
            c.toast(if done.is_ok() { "Copied" } else { "Couldn't copy it" })
        });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_no_folders() {
        assert_eq!(super::place(r"C:\Users\someone\app\src\queue.rs"), "src/queue.rs");
        assert_eq!(super::place("lib.rs"), "lib.rs");
    }
}
