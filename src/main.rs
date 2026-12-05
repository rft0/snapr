//! Snapr — a tiny Lightshot-style screen snipping tool.
//!
//! Runs in the system tray. Pressing PrtSc freezes the screen, lets you drag a
//! region, then copy it (Ctrl+C / Enter / double-click) or save it (Ctrl+S).

#![windows_subsystem = "windows"]

mod autostart;
mod capture;
mod icon;
mod output;
mod overlay;
mod util;

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use util::{copy_wstr, wide};

const WM_APP_CAPTURE: u32 = WM_APP + 1;
const WM_APP_TRAY: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;
const TIMER_DELAYED_CAPTURE: usize = 1;
const HOTKEY_ID: i32 = 1;

const CMD_CAPTURE: usize = 100;
const CMD_AUTOSTART: usize = 101;
const CMD_EXIT: usize = 102;

static MAIN_HWND: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TRAY_ICON: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn main_hwnd() -> HWND {
    MAIN_HWND.load(Ordering::Relaxed)
}

fn main() {
    unsafe {
        // The manifest already asks for this; calling it again is harmless.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as _);

        let mutex_name = wide("Local\\Snapr.SingleInstance");
        let _mutex = CreateMutexW(null(), 0, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            util::info_box(null_mut(), "Snapr is already running.\nLook for its icon in the system tray.");
            return;
        }

        let hinst = GetModuleHandleW(null());
        let class = wide("Snapr.Main");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
        overlay::register_class(hinst);

        let title = wide("Snapr");
        let hwnd = CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPED,
            0, 0, 0, 0, null_mut(), null_mut(), hinst, null(),
        );
        if hwnd.is_null() {
            util::error_box(null_mut(), "Snapr could not start (failed to create its window).");
            return;
        }
        MAIN_HWND.store(hwnd, Ordering::Relaxed);
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);

        TRAY_ICON.store(icon::create(GetSystemMetrics(SM_CXSMICON)), Ordering::Relaxed);
        tray_add(hwnd);

        // A low-level keyboard hook sees PrtSc before Windows does, so we can
        // swallow it. If that fails, fall back to a plain hotkey registration.
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), hinst, 0);
        let hotkey_ok = !hook.is_null() || RegisterHotKey(hwnd, HOTKEY_ID, MOD_NOREPEAT, VK_SNAPSHOT as u32) != 0;

        let autostarted = std::env::args().any(|a| a == autostart::AUTOSTART_FLAG);
        if !hotkey_ok {
            tray_balloon(hwnd, "Snapr couldn't grab the PrtSc key", "Another app is using it. Click the tray icon to capture instead.");
        } else if !autostarted {
            tray_balloon(hwnd, "Snapr is running", "Press PrtSc to capture a part of the screen.");
        }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !hook.is_null() {
            UnhookWindowsHookEx(hook);
        }
    }
}

/// Only plain PrtSc is ours; Alt+PrtSc, Win+PrtSc etc. keep their Windows behaviour.
unsafe fn modifiers_down() -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
        .iter()
        .any(|&vk| GetAsyncKeyState(vk as i32) < 0)
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        if kb.vkCode == VK_SNAPSHOT as u32 && !modifiers_down() {
            let msg = wparam as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                PostMessageW(main_hwnd(), WM_APP_CAPTURE, 0, 0);
            }
            return 1; // swallow both down and up
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn main_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_CAPTURE | WM_HOTKEY => {
            overlay::start();
            0
        }
        WM_TIMER if wparam == TIMER_DELAYED_CAPTURE => {
            KillTimer(hwnd, TIMER_DELAYED_CAPTURE);
            overlay::start();
            0
        }
        WM_APP_TRAY => {
            match lparam as u32 {
                // Small delay so the tray flyout/menu has faded before we freeze the screen.
                WM_LBUTTONUP => {
                    SetTimer(hwnd, TIMER_DELAYED_CAPTURE, 200, None);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => match tray_menu(hwnd) {
                    CMD_CAPTURE => {
                        SetTimer(hwnd, TIMER_DELAYED_CAPTURE, 250, None);
                    }
                    CMD_AUTOSTART => {
                        let want = !autostart::is_enabled();
                        if !autostart::set_enabled(want) {
                            util::error_box(null_mut(), "Couldn't change the \"Start with Windows\" setting.");
                        }
                    }
                    CMD_EXIT => {
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                },
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            overlay::close();
            tray_remove(hwnd);
            PostQuitMessage(0);
            0
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer restarted: put the icon back.
            tray_add(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Tray icon
// ---------------------------------------------------------------------------

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid
}

unsafe fn tray_add(hwnd: HWND) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = TRAY_ICON.load(Ordering::Relaxed);
    copy_wstr(&mut nid.szTip, "Snapr — press PrtSc to capture");
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn tray_remove(hwnd: HWND) {
    let nid = tray_data(hwnd);
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn tray_balloon(hwnd: HWND, title: &str, text: &str) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
    nid.hBalloonIcon = TRAY_ICON.load(Ordering::Relaxed);
    copy_wstr(&mut nid.szInfoTitle, title);
    copy_wstr(&mut nid.szInfo, text);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn tray_menu(hwnd: HWND) -> usize {
    let menu = CreatePopupMenu();
    let check = if autostart::is_enabled() { MF_CHECKED } else { MF_UNCHECKED };
    AppendMenuW(menu, MF_STRING, CMD_CAPTURE, wide("Capture area\tPrtSc").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING | check, CMD_AUTOSTART, wide("Start with Windows").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, CMD_EXIT, wide("Exit").as_ptr());
    SetMenuDefaultItem(menu, CMD_CAPTURE as u32, 0);

    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd); // required, or the menu won't close when clicking elsewhere
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    cmd as usize
}
