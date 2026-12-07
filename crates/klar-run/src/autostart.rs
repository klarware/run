//! File-based OS auto-start (Windows Startup-folder `.lnk` via COM, Linux XDG `.desktop`).

use std::path::PathBuf;

#[cfg(target_os = "windows")]
fn startup_link_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|ad| {
        PathBuf::from(ad)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join("Klar Run.lnk")
    })
}

#[cfg(not(target_os = "windows"))]
fn startup_link_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("autostart").join("klar-run.desktop"))
}

pub fn is_enabled() -> bool {
    startup_link_path().is_some_and(|p| p.exists())
}

pub fn set_enabled(enable: bool) -> Result<(), String> {
    let Some(link_path) = startup_link_path() else {
        return Err("could not resolve OS startup folder".to_owned());
    };
    if !enable {
        if link_path.exists() {
            std::fs::remove_file(&link_path).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(parent) = link_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "windows")]
    {
        create_windows_shortcut(&exe, "--daemon", &link_path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=Klar Run\nExec=\"{}\" --daemon\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        std::fs::write(&link_path, desktop).map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "windows")]
fn create_windows_shortcut(
    target: &std::path::Path,
    args: &str,
    link_path: &std::path::Path,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{ComInterface, PCWSTR};

    fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }
    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // SAFETY: Standard Win32 COM IShellLinkW / IPersistFile shortcut creation.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();
        let res = (|| -> Result<(), String> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance failed: {e}"))?;
            let t_wide = wide_os(target.as_os_str());
            link.SetPath(PCWSTR(t_wide.as_ptr()))
                .map_err(|e| format!("SetPath failed: {e}"))?;
            let a_wide = wide_str(args);
            link.SetArguments(PCWSTR(a_wide.as_ptr()))
                .map_err(|e| format!("SetArguments failed: {e}"))?;
            if let Some(parent) = target.parent() {
                let wd_wide = wide_os(parent.as_os_str());
                let _ = link.SetWorkingDirectory(PCWSTR(wd_wide.as_ptr()));
            }
            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("cast IPersistFile failed: {e}"))?;
            let l_wide = wide_os(link_path.as_os_str());
            persist
                .Save(PCWSTR(l_wide.as_ptr()), true)
                .map_err(|e| format!("IPersistFile::Save failed: {e}"))?;
            Ok(())
        })();
        if need_uninit {
            CoUninitialize();
        }
        res
    }
}
