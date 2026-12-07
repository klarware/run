//! OS-native detached launcher behind a mockable `Launcher` trait.
//!
//! On Windows, uses direct Win32 `ShellExecuteW` (avoiding `cmd /C start` command injection)
//! and `ILCreateFromPathW` + `SHOpenFolderAndSelectItems` (avoiding `explorer.exe /select,`
//! quoting/comma bugs).

use std::path::Path;

use crate::entry::{EntryKind, IndexEntry};
use crate::error::CoreError;

pub trait Launcher: Send + Sync {
    fn launch(&self, entry: &IndexEntry) -> Result<(), CoreError>;

    fn open_containing_folder(&self, entry: &IndexEntry) -> Result<(), CoreError> {
        let _ = entry;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct OsLauncher;

impl Launcher for OsLauncher {
    fn launch(&self, entry: &IndexEntry) -> Result<(), CoreError> {
        launch_target(&entry.target, entry.kind)
    }

    fn open_containing_folder(&self, entry: &IndexEntry) -> Result<(), CoreError> {
        reveal_target(&entry.target, entry.kind)
    }
}

#[cfg(target_os = "windows")]
fn launch_target(target: &Path, _kind: EntryKind) -> Result<(), CoreError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Direct Win32 ShellExecuteW call; bypasses cmd.exe so filenames with
    // &, |, ^, %, or quotes can never inject shell commands.
    let res = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if res.0 <= 32 {
        return Err(CoreError::Launch(format!(
            "ShellExecuteW failed (code {}) for {}",
            res.0,
            target.display()
        )));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn reveal_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows::core::PCWSTR;

    let target_str = target.to_string_lossy();
    if target_str.starts_with("shell:") {
        return Err(CoreError::Launch(
            "Windows Store apps do not have a browsable folder".to_owned(),
        ));
    }
    if kind == EntryKind::Directory {
        return launch_target(target, kind);
    }

    let wide: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Standard Win32 Shell PIDL reveal; handles spaces, commas, and Unicode cleanly.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();
        let res = (|| -> Result<(), CoreError> {
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                return Err(CoreError::Launch(format!(
                    "could not resolve shell item for {}",
                    target.display()
                )));
            }
            let open_res = SHOpenFolderAndSelectItems(pidl, None, 0);
            ILFree(Some(pidl));
            open_res.map_err(|e| CoreError::Launch(format!("failed to reveal: {e}")))
        })();
        if need_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(not(target_os = "windows"))]
fn launch_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
    use std::process::{Command, Stdio};
    let res = match kind {
        EntryKind::App => Command::new(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn(),
        EntryKind::File | EntryKind::Directory => Command::new("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn(),
    };
    res.map_err(|e| CoreError::Launch(format!("failed to launch {}: {e}", target.display())))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn reveal_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
    use std::process::{Command, Stdio};
    let folder = if kind == EntryKind::Directory {
        target
    } else {
        target.parent().unwrap_or(target)
    };
    Command::new("xdg-open")
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CoreError::Launch(format!("failed to reveal {}: {e}", folder.display())))?;
    Ok(())
}
