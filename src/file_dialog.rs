// SPDX-License-Identifier: GPL-3.0-only

//! Yes/No questions in a Windows message box. Choosing files uses the program's own dialog
//! (`file_browser`).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW},
};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

pub(super) fn confirm(window: Option<&Window>, title: &str, message: &OsStr) -> bool {
    let title = wide(title);
    let message = wide(message);
    // MessageBoxW borrows the null-terminated buffers until it returns.
    let result = unsafe {
        MessageBoxW(owner(window), message.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2)
    };
    result == IDYES
}

fn owner(window: Option<&Window>) -> HWND {
    match window.and_then(|window| window.window_handle().ok()).map(|handle| handle.as_raw()) {
        Some(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as _,
        _ => std::ptr::null_mut(),
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}
