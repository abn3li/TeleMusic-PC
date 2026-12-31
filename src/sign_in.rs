//! The Google sign-in window. It runs as a process of its own (this same exe, started with
//! `FLAG`), so the browser it needs is gone from memory once it closes. Google's page is shown as
//! it is: passwords are typed into it and never pass through here. When YouTube Music says someone
//! is signed in, its session is written to standard output, for the app that started this.
use crate::{
    SignInWindow,
    account::{MUSIC, Session, secret},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use wry::{
    NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
    dpi::{PhysicalPosition, PhysicalSize},
};

pub const FLAG: &str = "--youtube-sign-in";
const START: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
/// Asked on YouTube Music's own pages only, never on Google's.
const PROBE: &str = "(function() {
    if (location.origin !== 'https://music.youtube.com') return null;
    const c = window.ytcfg && window.ytcfg.data_ || {};
    return {in: c.LOGGED_IN === true, user: String(c.SESSION_INDEX || 0), page: c.DELEGATED_SESSION_ID || '', visitor: c.VISITOR_DATA || ''};
})()";

fn start() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("TELEMUSIC_SIGN_IN") {
        return url;
    }
    START.into()
}

fn host(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    (u.scheme() == "https" && u.username().is_empty() && u.port().is_none()).then(|| u.host_str().map(str::to_owned))?
}

fn refused(url: &str) -> bool {
    host(url).as_deref() == Some("accounts.google.com")
        && (url.contains("/rejected") || url.contains("disallowed_useragent"))
}

/// Reads PROBE's answer. None: nobody is signed in yet.
fn session(answer: &str, cookies: String) -> Option<Session> {
    let v: Value = serde_json::from_str(answer).ok()?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    (v["in"] == true && secret(&cookies).is_some()).then(|| Session {
        cookies,
        user: text("user"),
        page: text("page"),
        visitor: text("visitor"),
        ..Default::default()
    })
}

fn area(w: &SignInWindow) -> Rect {
    let (size, k) = (w.window().size(), w.window().scale_factor());
    let top = (w.get_bar() * k).round() as u32;
    Rect {
        position: PhysicalPosition::new(0, top as i32).into(),
        size: PhysicalSize::new(size.width, size.height.saturating_sub(top)).into(),
    }
}

fn open(w: &SignInWindow, context: &mut WebContext, loaded: mpsc::Sender<String>) -> Result<WebView> {
    let handle = w.window().window_handle();
    Ok(WebViewBuilder::new_with_web_context(context)
        .with_incognito(true)
        .with_devtools(false)
        .with_general_autofill_enabled(false)
        .with_bounds(area(w))
        .with_navigation_handler(|url| url.starts_with("https://") || url == "about:blank")
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) {
                _ = loaded.send(url);
            }
        })
        .with_url(start())
        .build_as_child(&handle)?)
}

/// `args`: a folder for the browser's own files, then the theme's colours.
pub fn run(mut args: impl Iterator<Item = String>) -> Result<()> {
    let folder = PathBuf::from(args.next().context("No folder")?);
    #[cfg(debug_assertions)]
    if start() == "session" {
        println!(
            "{}",
            json!({"session": Session { cookies: "SID=x; SAPISID=mock".into(), visitor: "Cgmock".into(), ..Default::default() }})
        );
        return Ok(());
    }
    let w = SignInWindow::new()?;
    let mut colour = || {
        slint::Color::from_argb_encoded(
            args.next().and_then(|c| u32::from_str_radix(&c, 16).ok()).unwrap_or(0xFF80_8080),
        )
    };
    w.set_back(colour());
    w.set_ink(colour());
    w.set_dim(colour());
    w.on_cancel(|| _ = slint::quit_event_loop());
    w.window().on_close_requested(|| {
        _ = slint::quit_event_loop();
        CloseRequestResponse::HideWindow
    });
    w.show()?;

    let context = Rc::new(RefCell::new(WebContext::new(Some(folder))));
    let view: Rc<RefCell<Option<WebView>>> = Rc::default();
    let (loaded, pages) = mpsc::channel();
    let (asked, answers) = mpsc::channel::<String>();
    let (kept, busy, ticks) = (view.clone(), Cell::new(false), Cell::new(0u32));
    let (weak, last) = (w.as_weak(), Cell::new(w.window().size()));
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        // Windows runs other events while the browser is being asked something, this timer's too.
        if busy.replace(true) {
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        ticks.set(ticks.get() + 1);
        if kept.borrow().is_none() {
            match open(&w, &mut context.borrow_mut(), loaded.clone()) {
                Ok(v) => *kept.borrow_mut() = Some(v),
                Err(e) => {
                    println!("{}", json!({"error": format!("Couldn't open the sign-in page. It needs Microsoft Edge WebView2, which Windows 11 has built in. ({e:#})")}));
                    _ = slint::quit_event_loop();
                    return;
                }
            }
        }
        if let Some(v) = &*kept.borrow() {
            if last.replace(w.window().size()) != w.window().size() {
                _ = v.set_bounds(area(&w));
            }
            for url in pages.try_iter() {
                #[cfg(debug_assertions)]
                eprintln!("page: {}", host(&url).unwrap_or_default());
                w.set_refused(refused(&url));
            }
            // The page can finish signing in without loading anew, so it's asked every second.
            let there = v.url().is_ok_and(|u| host(&u).as_deref() == Some("music.youtube.com"));
            if there && ticks.get().is_multiple_of(10) {
                let asked = asked.clone();
                _ = v.evaluate_script_with_callback(PROBE, move |a| _ = asked.send(a));
            }
            for a in answers.try_iter() {
                let cookies = v.cookies_for_url(MUSIC).unwrap_or_default();
                #[cfg(debug_assertions)]
                eprintln!("asked: signed in {}, {} cookies, {} unseen by scripts", a.contains(r#""in":true"#), cookies.len(), cookies.iter().filter(|c| c.http_only() == Some(true)).count());
                let cookies: Vec<String> = cookies.iter().map(|c| format!("{}={}", c.name(), c.value())).collect();
                if let Some(s) = session(&a, cookies.join("; ")) {
                    println!("{}", json!({"session": s}));
                    _ = slint::quit_event_loop();
                    return;
                }
            }
        }
        busy.set(false);
    });
    slint::run_event_loop()?;
    drop(timer);
    view.borrow_mut().take();
    Ok(())
}

/// Microsoft's loader, which finds the browser Windows has. Its crate would have the exe refuse to
/// start without the DLL beside it, so the DLL is carried inside instead: these stand in for its
/// functions, and load it on first use.
#[cfg(windows)]
mod loader {
    use std::{
        ffi::{CStr, c_void},
        os::windows::ffi::OsStrExt,
        sync::OnceLock,
    };

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(path: *const u16) -> *mut c_void;
        fn GetProcAddress(library: *mut c_void, name: *const i8) -> *mut c_void;
    }

    const FAILED: i32 = 0x8007_007Eu32 as i32; // module not found

    fn find(name: &CStr) -> Option<*mut c_void> {
        static LIBRARY: OnceLock<usize> = OnceLock::new();
        let library = *LIBRARY.get_or_init(|| {
            // The folder the browser's files go to: this process's own, emptied when it ends.
            let Some(folder) = std::env::args().nth(2) else { return 0 };
            let path = std::path::Path::new(&folder).join("WebView2Loader.dll");
            if std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::write(&path, include_bytes!("../assets/webview2/WebView2Loader.dll")))
                .is_err()
            {
                return 0;
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: `wide` ends in a zero and outlives the call.
            unsafe { LoadLibraryW(wide.as_ptr()) as usize }
        });
        if library == 0 {
            return None;
        }
        // SAFETY: the library stays loaded, and `name` ends in a zero.
        let f = unsafe { GetProcAddress(library as *mut c_void, name.as_ptr().cast()) };
        (!f.is_null()).then_some(f)
    }

    macro_rules! stand_in {
        ($name:ident($($arg:ident: $kind:ty),* $(,)?)) => {
            /// # Safety
            /// As WebView2.h says: every argument goes to the DLL's function of this name.
            #[unsafe(no_mangle)]
            #[allow(non_snake_case)]
            pub unsafe extern "system" fn $name($($arg: $kind),*) -> i32 {
                let Some(f) = find(unsafe { CStr::from_bytes_with_nul_unchecked(concat!(stringify!($name), "\0").as_bytes()) }) else { return FAILED };
                // SAFETY: WebView2.h gives the function this signature.
                let f: unsafe extern "system" fn($($kind),*) -> i32 = unsafe { std::mem::transmute(f) };
                unsafe { f($($arg),*) }
            }
        };
    }
    stand_in!(
        CreateCoreWebView2EnvironmentWithOptions(
            browser: *const u16,
            folder: *const u16,
            options: *mut c_void,
            done: *mut c_void,
        )
    );
    stand_in!(GetAvailableCoreWebView2BrowserVersionString(browser: *const u16, version: *mut *mut u16));
    stand_in!(CompareBrowserVersions(a: *const u16, b: *const u16, result: *mut i32));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_finished_session_counts() {
        let cookies = || "SID=a; SAPISID=b".to_owned();
        let s = session(r#"{"in":true,"user":"1","page":"","visitor":"Cg"}"#, cookies()).unwrap();
        assert_eq!((s.user.as_str(), s.visitor.as_str(), s.cookies.as_str()), ("1", "Cg", "SID=a; SAPISID=b"));
        assert!(session(r#"{"in":false}"#, cookies()).is_none());
        assert!(session(r#"{"in":true}"#, "SID=a".into()).is_none());
        assert!(session("null", cookies()).is_none());
    }

    #[test]
    fn knows_the_pages() {
        assert_eq!(host("https://music.youtube.com/?a=1").as_deref(), Some("music.youtube.com"));
        for bad in ["http://music.youtube.com/", "https://x@music.youtube.com/", "https://music.youtube.com:8443/"] {
            assert_eq!(host(bad), None, "{bad}");
        }
        assert_ne!(host("https://music.youtube.com.evil.example/").as_deref(), Some("music.youtube.com"));
        assert!(
            refused("https://accounts.google.com/v3/signin/rejected?x=1") && !refused("https://evil.example/rejected")
        );
    }
}
