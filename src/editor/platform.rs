use bevy::window::RawHandleWrapper;
use raw_window_handle::RawWindowHandle;
use std::{
    ffi::OsStr,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Dwm::DwmFlush,
    UI::{Controls::Dialogs::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
};

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

pub fn hwnd(handle: &RawHandleWrapper) -> HWND {
    let RawWindowHandle::Win32(window) = handle.get_window_handle() else {
        unreachable!()
    };
    window.hwnd.get() as HWND
}

pub fn confirm(owner: HWND, message: &str) -> bool {
    unsafe {
        MessageBoxW(
            owner,
            wide(message).as_ptr(),
            wide("Nyra").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub fn error(owner: HWND, message: &str) {
    unsafe {
        MessageBoxW(
            owner,
            wide(message).as_ptr(),
            wide("Nyra").as_ptr(),
            MB_ICONERROR,
        );
    }
}

pub fn without_window<T>(owner: HWND, capture: impl FnOnce() -> T) -> T {
    unsafe {
        ShowWindow(owner, SW_HIDE);
        DwmFlush();
    }
    let result = capture();
    unsafe {
        ShowWindow(owner, SW_SHOW);
        SetForegroundWindow(owner);
    }
    result
}

pub enum FileKind {
    Open,
    New,
    Script,
    Image,
}

pub fn pick(owner: HWND, directory: &Path, kind: FileKind) -> Result<Option<PathBuf>, String> {
    let (filter, title) = match kind {
        FileKind::Script => ("TypeScript\0*.ts;*.mts\0", "选择脚本"),
        FileKind::Image => ("PNG\0*.png\0", "选择模板"),
        FileKind::Open => ("Nyra · JSON\0*.json\0", "打开策略"),
        FileKind::New => ("Nyra · JSON\0*.json\0", "新建策略文件"),
    };
    let filter = wide(filter);
    let title = wide(title);
    let directory = wide(directory);
    let extension = wide("json");
    let mut path = vec![0u16; 32768];
    let new = matches!(kind, FileKind::New);
    let mut info = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        lpstrTitle: title.as_ptr(),
        nMaxFile: path.len() as u32,
        lpstrInitialDir: directory.as_ptr(),
        lpstrDefExt: if new {
            extension.as_ptr()
        } else {
            std::ptr::null()
        },
        Flags: OFN_EXPLORER
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | if new { 0 } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    let result = unsafe {
        if new {
            GetSaveFileNameW(&mut info)
        } else {
            GetOpenFileNameW(&mut info)
        }
    };
    if result == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(format!("文件选择失败 · {code}"))
        };
    }
    let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..len]));
    if new && (path.exists() || path.extension().is_none_or(|ext| ext != "json")) {
        return Err("请使用尚未占用的 .json 文件名".into());
    }
    Ok(Some(path))
}

pub fn edit_script(owner: HWND, path: &Path) -> Result<(), String> {
    if !path.is_file() || !matches!(path.extension().and_then(OsStr::to_str), Some("ts" | "mts")) {
        return Err("请先保存并确认脚本路径".into());
    }
    let result = unsafe {
        ShellExecuteW(
            owner,
            wide("edit").as_ptr(),
            wide(path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        Command::new("notepad.exe")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
