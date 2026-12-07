//! Pure Win32 system tray icon + global hotkey (`RegisterHotKey`) loop for `klar-run --daemon`.

#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "windows")]
pub struct TrayCallbacks {
    pub on_open: Box<dyn Fn() + Send + Sync>,
    pub on_reindex: Box<dyn Fn() + Send + Sync>,
    pub on_toggle_autostart: Box<dyn Fn() -> bool + Send + Sync>,
    pub is_autostart: Box<dyn Fn() -> bool + Send + Sync>,
    pub on_quit: Box<dyn Fn() + Send + Sync>,
}

#[cfg(target_os = "windows")]
fn parse_hotkey(spec: &str) -> (u32, u32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_SPACE,
    };
    let mut mods = MOD_NOREPEAT.0;
    let mut vk: u32 = u32::from(VK_SPACE.0);
    for part in spec.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "alt" => mods |= MOD_ALT.0,
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "shift" => mods |= MOD_SHIFT.0,
            "win" | "super" | "meta" => mods |= MOD_WIN.0,
            "space" => vk = u32::from(VK_SPACE.0),
            s if s.len() == 1 => {
                let b = s.as_bytes()[0].to_ascii_uppercase();
                if b.is_ascii_alphanumeric() {
                    vk = u32::from(b);
                }
            }
            _ => {}
        }
    }
    if mods == MOD_NOREPEAT.0 {
        mods |= MOD_ALT.0;
    }
    (mods, vk)
}

#[cfg(target_os = "windows")]
pub fn run_tray_and_hotkey(
    hotkey_spec: &str,
    shutdown: Arc<AtomicBool>,
    callbacks: TrayCallbacks,
) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicU32;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_CHECKED,
        MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP,
        WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    const WM_TRAY: u32 = WM_APP + 1;
    const HOTKEY_ID: i32 = 1;
    const ID_OPEN: usize = 1001;
    const ID_REINDEX: usize = 1002;
    const ID_AUTOSTART: usize = 1003;
    const ID_QUIT: usize = 1004;

    static STATE: OnceLock<(TrayCallbacks, Arc<AtomicBool>)> = OnceLock::new();
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
    let _ = STATE.set((callbacks, shutdown));

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_HOTKEY => {
                    if let Some((cb, _)) = STATE.get() {
                        (cb.on_open)();
                    }
                    LRESULT(0)
                }
                WM_TRAY => {
                    let evt = (lparam.0 & 0xFFFF) as u32;
                    if evt == WM_LBUTTONUP {
                        if let Some((cb, _)) = STATE.get() {
                            (cb.on_open)();
                        }
                    } else if evt == WM_RBUTTONUP
                        && let Ok(menu) = CreatePopupMenu()
                    {
                        let autostart = STATE.get().is_some_and(|(cb, _)| (cb.is_autostart)());
                        let open_w = wide("Open Klar Run");
                        let reindex_w = wide("Reindex Now");
                        let auto_w = wide("Start with Windows");
                        let quit_w = wide("Quit");
                        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, PCWSTR(open_w.as_ptr()));
                        let _ =
                            AppendMenuW(menu, MF_STRING, ID_REINDEX, PCWSTR(reindex_w.as_ptr()));
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED },
                            ID_AUTOSTART,
                            PCWSTR(auto_w.as_ptr()),
                        );
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, PCWSTR(quit_w.as_ptr()));

                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            None,
                        );
                        // KB135788: ensures menu dismisses cleanly when clicking outside
                        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
                        let _ = DestroyMenu(menu);
                    }
                    LRESULT(0)
                }
                WM_COMMAND => {
                    let cmd = wparam.0 & 0xFFFF;
                    if let Some((cb, shut)) = STATE.get() {
                        match cmd {
                            ID_OPEN => (cb.on_open)(),
                            ID_REINDEX => (cb.on_reindex)(),
                            ID_AUTOSTART => {
                                let _ = (cb.on_toggle_autostart)();
                            }
                            ID_QUIT => {
                                shut.store(true, Ordering::SeqCst);
                                (cb.on_quit)();
                                PostQuitMessage(0);
                            }
                            _ => {}
                        }
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                _ => {
                    let tb = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
                    if tb != 0 && msg == tb {
                        if let Ok(hinst) = GetModuleHandleW(None) {
                            let hinst: HINSTANCE = hinst.into();
                            let icon = LoadIconW(hinst, PCWSTR(std::ptr::without_provenance(1)))
                                .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                                .unwrap_or_default();
                            let nid = NOTIFYICONDATAW {
                                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                                hWnd: hwnd,
                                uID: 1,
                                uFlags: NIF_MESSAGE | NIF_ICON,
                                uCallbackMessage: WM_TRAY,
                                hIcon: icon,
                                ..Default::default()
                            };
                            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
                        }
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
        }
    }

    let (mods, vk) = parse_hotkey(hotkey_spec);

    // SAFETY: Standard Win32 hidden message window for Shell_NotifyIconW + RegisterHotKey.
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?
            .into();
        let class_name = wide("KlarRunDaemonClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let title = wide("Klar Run Daemon");
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        );
        if hwnd.0 == 0 {
            return Err("CreateWindowExW failed".to_owned());
        }

        if RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk).is_err() {
            klar_run_core::diag::error(&format!(
                "failed to register global hotkey '{hotkey_spec}' (may already be in use)"
            ));
        } else {
            klar_run_core::diag::info(&format!("registered global hotkey '{hotkey_spec}'"));
        }

        let icon = LoadIconW(hinst, PCWSTR(std::ptr::without_provenance(1)))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
        let mut tip = [0u16; 128];
        for (dst, src) in tip
            .iter_mut()
            .zip(format!("Klar Run ({hotkey_spec})").encode_utf16())
        {
            *dst = src;
        }
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            szTip: tip,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let tb_name = wide("TaskbarCreated");
        TASKBAR_CREATED_MSG.store(
            RegisterWindowMessageW(PCWSTR(tb_name.as_ptr())),
            Ordering::Relaxed,
        );

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}
