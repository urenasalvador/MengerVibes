// SPDX-License-Identifier: GPL-3.0-only

use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER,
            OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_NOTESTFILECREATE, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
        WindowsAndMessaging::{
            IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        },
    },
};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

pub(super) enum Mode {
    Open,
    Save,
}

pub(super) fn choose(
    window: Option<&Window>,
    mode: Mode,
    title: &str,
    filter: &str,
    suggestion: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let title = wide(title);
    let filter = wide(filter);
    let mut file = vec![0u16; 32768];
    if let Some(path) = suggestion {
        let suggestion = wide(path.as_os_str());
        if suggestion.len() <= file.len() {
            file[..suggestion.len()].copy_from_slice(&suggestion);
        }
    }

    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner(window),
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR
            | match mode {
                Mode::Open => OFN_FILEMUSTEXIST,
                Mode::Save => OFN_NOTESTFILECREATE,
            },
        ..Default::default()
    };
    // The dialog uses the live UTF-16 buffers synchronously.
    let accepted = unsafe {
        match mode {
            Mode::Open => GetOpenFileNameW(&mut dialog),
            Mode::Save => GetSaveFileNameW(&mut dialog),
        }
    };
    if accepted == 0 {
        let error = unsafe { CommDlgExtendedError() };
        return if error == 0 { Ok(None) } else { Err(format!("File dialog error 0x{error:04X}")) };
    }
    let end = file.iter().position(|&unit| unit == 0).unwrap_or(file.len());
    Ok(Some(OsString::from_wide(&file[..end]).into()))
}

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
