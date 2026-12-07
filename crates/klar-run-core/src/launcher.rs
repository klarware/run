//! OS-native detached launcher behind a mockable `Launcher` trait.

use std::path::Path;
use std::process::{Command, Stdio};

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
fn reveal_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
    let target_str = target.to_string_lossy();
    if target_str.starts_with("shell:") {
        return Err(CoreError::Launch(
            "Windows Store apps do not have a browsable folder".to_owned(),
        ));
    }
    let mut cmd = Command::new("explorer.exe");
    if kind == EntryKind::Directory {
        cmd.arg(target);
    } else {
        cmd.arg(format!("/select,{}", target.display()));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CoreError::Launch(format!("failed to reveal {}: {e}", target.display())))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn reveal_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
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

#[cfg(target_os = "windows")]
fn launch_target(target: &Path, _kind: EntryKind) -> Result<(), CoreError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CoreError::Launch(format!("failed to open {}: {e}", target.display())))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch_target(target: &Path, kind: EntryKind) -> Result<(), CoreError> {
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
