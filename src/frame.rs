//! The window's top edge is the app's own: Windows' title bar is taken off and its place given to
//! the page. Windows still moves, snaps, resizes and shadows the window, because it's told where
//! the title bar and its three buttons are.
use crate::{MainWindow, on_ui};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use std::cell::Cell;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent},
        Shell::{ABM_GETAUTOHIDEBAREX, APPBARDATA, DefSubclassProc, SHAppBarMessage, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

/// Logical pixels, the same as in app.slint.
const BAR: i32 = 32;
const BUTTON: i32 = 46;

thread_local! {
    /// The button under the pointer and the one held down: 1 minimize, 2 maximize, 3 close.
    static HOVER: Cell<i32> = const { Cell::new(0) };
    static PRESS: Cell<i32> = const { Cell::new(0) };
}

/// Takes the title bar off. False while the window isn't there yet.
pub fn install(ui: &MainWindow) -> bool {
    let window = ui.window().window_handle();
    let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|w| w.as_raw()) else { return false };
    let hwnd = HWND(h.hwnd.get() as *mut _);
    // SAFETY: the handle is this thread's own window, alive while `ui` is; the procedure is a plain
    // function, so it outlives the window.
    unsafe {
        let done = SetWindowSubclass(hwnd, Some(procedure), 1, 0).as_bool();
        ui.global::<crate::App>().set_own_frame(done);
        if done {
            // The page got the title bar's height as well; give it back, or the window starts too tall.
            let mut r = RECT::default();
            let keep = if IsZoomed(hwnd).as_bool() || GetWindowRect(hwnd, &mut r).is_err() {
                SWP_NOSIZE
            } else {
                SET_WINDOW_POS_FLAGS(0)
            };
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | keep;
            _ = SetWindowPos(hwnd, None, 0, 0, r.right - r.left, r.bottom - r.top - title_bar(hwnd), flags);
            ui.global::<crate::App>().set_win_max(IsZoomed(hwnd).as_bool());
        }
    }
    true
}

fn show_buttons() {
    let (hover, press) = (HOVER.get(), PRESS.get());
    on_ui(move |c| {
        c.app().set_win_hover(hover);
        c.app().set_win_press(press);
    });
}

fn button_of(hit: WPARAM) -> i32 {
    match hit.0 as u32 {
        HTMINBUTTON => 1,
        HTMAXBUTTON => 2,
        HTCLOSE => 3,
        _ => 0,
    }
}

fn hover(button: i32) {
    if HOVER.replace(button) != button {
        show_buttons();
    }
}

/// What a button does; also for screen readers, which press them without a pointer.
pub fn press(hwnd: HWND, button: i32) {
    // SAFETY: only asks about, and posts to, a window; one that's gone just fails.
    unsafe {
        let what = match button {
            1 => SC_MINIMIZE,
            2 if IsZoomed(hwnd).as_bool() => SC_RESTORE,
            2 => SC_MAXIMIZE,
            3 => SC_CLOSE,
            _ => return,
        };
        _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(what as usize), LPARAM(0));
    }
}

pub fn press_in(ui: &MainWindow, button: i32) {
    if let Ok(RawWindowHandle::Win32(h)) = ui.window().window_handle().window_handle().map(|w| w.as_raw()) {
        press(HWND(h.hwnd.get() as *mut _), button);
    }
}

/// Which part of the window a point is on, `inside` it being Windows' word for the page.
fn part(x: i32, y: i32, width: i32, dpi: i32, edge: i32, zoomed: bool) -> u32 {
    let px = |v: i32| v * dpi / 96;
    if !zoomed && y < edge {
        return if x < edge {
            HTTOPLEFT
        } else if x >= width - edge {
            HTTOPRIGHT
        } else {
            HTTOP
        };
    }
    if y >= px(BAR) {
        return HTCLIENT;
    }
    match (width - 1 - x) / px(BUTTON) {
        0 => HTCLOSE,
        1 => HTMAXBUTTON,
        2 => HTMINBUTTON,
        _ => HTCAPTION,
    }
}

/// How far a maximized window's frame reaches past the screen, which is also how thick the edge is.
unsafe fn edge(hwnd: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// The height of the title bar that was taken off, its edge included.
unsafe fn title_bar(hwnd: HWND) -> i32 {
    unsafe { edge(hwnd) + GetSystemMetricsForDpi(SM_CYCAPTION, GetDpiForWindow(hwnd)) }
}

/// Windows' own menu for a window, the one a right click on a title bar opens.
unsafe fn menu(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let (menu, max) = (GetSystemMenu(hwnd, false), IsZoomed(hwnd).as_bool());
        for (what, on) in [
            (SC_RESTORE, max),
            (SC_MOVE, !max),
            (SC_SIZE, !max),
            (SC_MINIMIZE, true),
            (SC_MAXIMIZE, !max),
            (SC_CLOSE, true),
        ] {
            _ = EnableMenuItem(menu, what, if on { MF_ENABLED } else { MF_GRAYED });
        }
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, hwnd, None).0;
        if picked != 0 {
            _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(picked as usize), LPARAM(0));
        }
    }
}

/// A taskbar that hides itself comes back only if a pixel is left for the pointer to reach.
unsafe fn spare_taskbar(hwnd: HWND, r: &mut RECT) {
    unsafe {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
            return;
        }
        // Left, top, right, bottom.
        for side in 0..4 {
            let mut bar = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                uEdge: side,
                rc: m.rcMonitor,
                ..Default::default()
            };
            if SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 {
                match side {
                    0 => r.left += 2,
                    1 => r.top += 2,
                    2 => r.right -= 2,
                    _ => r.bottom -= 2,
                }
            }
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    // SAFETY: called by Windows with the message's own parameters, each read as that message defines.
    unsafe {
        let pass = || DefSubclassProc(hwnd, msg, w, l);
        match msg {
            WM_NCCALCSIZE if w.0 != 0 => {
                let r = &mut (*(l.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                let top = r.top;
                let answer = pass();
                r.top = top;
                if IsZoomed(hwnd).as_bool() {
                    r.top += edge(hwnd);
                    spare_taskbar(hwnd, r);
                }
                answer
            }
            WM_GETMINMAXINFO => {
                // winit still counts the title bar into the smallest height.
                let answer = pass();
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize.y -= title_bar(hwnd);
                answer
            }
            WM_NCHITTEST => {
                // The other three edges are still Windows' own.
                let answer = pass();
                if answer.0 as u32 != HTCLIENT {
                    return answer;
                }
                let mut at = POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 };
                let mut r = RECT::default();
                if !windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut at).as_bool()
                    || GetClientRect(hwnd, &mut r).is_err()
                {
                    return answer;
                }
                LRESULT(part(at.x, at.y, r.right, GetDpiForWindow(hwnd) as i32, edge(hwnd), IsZoomed(hwnd).as_bool())
                    as isize)
            }
            WM_NCMOUSEMOVE => {
                let button = button_of(w);
                if button != 0 {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    _ = TrackMouseEvent(&mut t);
                }
                hover(button);
                if button != 0 { LRESULT(0) } else { pass() }
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                PRESS.set(0);
                hover(0);
                pass()
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if button_of(w) != 0 => {
                PRESS.set(button_of(w));
                show_buttons();
                LRESULT(0)
            }
            WM_NCLBUTTONUP if button_of(w) != 0 => {
                if PRESS.replace(0) == button_of(w) {
                    press(hwnd, button_of(w));
                }
                show_buttons();
                LRESULT(0)
            }
            WM_NCRBUTTONUP if w.0 as u32 == HTCAPTION => {
                menu(hwnd, l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
                LRESULT(0)
            }
            WM_SIZE => {
                let max = w.0 as u32 == SIZE_MAXIMIZED;
                if w.0 as u32 != SIZE_MINIMIZED {
                    on_ui(move |c| c.app().set_win_max(max));
                }
                pass()
            }
            WM_ACTIVATE => {
                let on = w.0 as u16 != 0;
                on_ui(move |c| c.app().set_win_active(on));
                pass()
            }
            WM_DPICHANGED => {
                // winit would add room for a title bar with every move between screens.
                let r = *(l.0 as *const RECT);
                let answer = pass();
                if !IsZoomed(hwnd).as_bool() {
                    _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                answer
            }
            _ => pass(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_parts() {
        let at = |x, y| part(x, y, 1240, 96, 8, false);
        assert_eq!([at(3, 2), at(600, 2), at(1239, 2)], [HTTOPLEFT, HTTOP, HTTOPRIGHT]);
        assert_eq!(
            [at(1239, 20), at(1180, 20), at(1110, 20), at(600, 20), at(600, 40)],
            [HTCLOSE, HTMAXBUTTON, HTMINBUTTON, HTCAPTION, HTCLIENT]
        );
        // Maximized, the corner itself closes; at 150% everything is half as big again.
        assert_eq!(part(1919, 0, 1920, 96, 8, true), HTCLOSE);
        assert_eq!(
            [part(1235 - 69, 47, 1240, 144, 11, false), part(600, 60, 1240, 144, 11, false)],
            [HTMAXBUTTON, HTCLIENT]
        );
    }
}
