//! One TeleMusic at a time: two would write to the same library and clear each other's songs. A
//! second one shows the first one's window and closes.
use std::path::Path;
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_TIMEOUT},
        System::Threading::{CreateMutexW, WaitForSingleObject},
        UI::WindowsAndMessaging::{FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow},
    },
    core::{HSTRING, PCWSTR, w},
};

/// One that crashed or is being updated opens the next while it's still closing, in milliseconds.
const CLOSING: u32 = 1500;

/// Held while the app runs.
pub struct Only(HANDLE);

impl Drop for Only {
    fn drop(&mut self) {
        // SAFETY: made by CreateMutexW and closed once.
        unsafe { _ = CloseHandle(self.0) };
    }
}

/// None when TeleMusic is open already with this data folder.
pub fn only(data: &Path) -> windows::core::Result<Option<Only>> {
    use sha2::{Digest, Sha256};
    let folder = data.to_string_lossy().to_lowercase();
    let short: String = Sha256::digest(folder.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    // SAFETY: the name outlives the call, and the handle is only used here and closed by `Only`.
    unsafe {
        let handle = CreateMutexW(None, true, &HSTRING::from(format!("Local\\TeleMusic-{short}")))?;
        let there = GetLastError() == ERROR_ALREADY_EXISTS;
        let me = Only(handle);
        Ok((!there || WaitForSingleObject(handle, CLOSING) != WAIT_TIMEOUT).then_some(me))
    }
}

pub fn show_the_other() {
    // SAFETY: only asks about a window and brings it forward; one that's gone just fails.
    unsafe {
        if let Ok(window) = FindWindowW(PCWSTR::null(), w!("TeleMusic")) {
            if IsIconic(window).as_bool() {
                _ = ShowWindow(window, SW_RESTORE);
            }
            _ = SetForegroundWindow(window);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_second_one_is_told() {
        let data = std::env::temp_dir().join(format!("telemusic-single-{}", std::process::id()));
        let first = super::only(&data).unwrap();
        assert!(first.is_some());
        // Windows lets the same thread have it again, so the second asks from another.
        let ask =
            |d: std::path::PathBuf| std::thread::spawn(move || super::only(&d).unwrap().is_some()).join().unwrap();
        assert!(!ask(data.clone()) && ask(data.join("other")));
        drop(first);
        assert!(ask(data));
    }
}
