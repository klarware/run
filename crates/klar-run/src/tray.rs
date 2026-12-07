//! Pure Win32 system tray icon + global hotkey (`RegisterHotKey`) loop for `klar-run --daemon`.

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(target_os = "windows")]
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static PENDING_HOTKEY: OnceLock<Mutex<String>> = OnceLock::new();
#[cfg(target_os = "windows")]
const WM_RELOAD_HOTKEY: u32 = 0x8000 + 2; // WM_APP + 2

/// Ask the running Windows tray loop to re-register a new global hotkey immediately.
#[cfg(target_os = "windows")]
pub fn reload_hotkey(new_spec: &str) {
    let lock = PENDING_HOTKEY.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut g) = lock.lock() {
        *g = new_spec.to_owned();
    }
    let hwnd = TRAY_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
        // SAFETY: Posting an application-defined message to our own tray HWND.
        unsafe {
            let _ = PostMessageW(HWND(hwnd), WM_RELOAD_HOTKEY, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn reload_hotkey(_new_spec: &str) {}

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
    use std::sync::atomic::AtomicU32;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, RegisterHotKey, SendInput,
        UnregisterHotKey, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallNextHookEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HC_ACTION, HHOOK,
        IDI_APPLICATION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LoadIconW, MF_CHECKED, MF_SEPARATOR,
        MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, SetWindowsHookExW, TPM_BOTTOMALIGN,
        TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
        WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
        WM_SYSKEYDOWN, WNDCLASSW,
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
    static HOOK_MODS: AtomicU32 = AtomicU32::new(0);
    static HOOK_VK: AtomicU32 = AtomicU32::new(0);
    static HOOK_HWND: AtomicIsize = AtomicIsize::new(0);
    static ACTIVE_HOOK: AtomicIsize = AtomicIsize::new(0);
    static ACTIVE_REG: AtomicBool = AtomicBool::new(false);
    let _ = STATE.set((callbacks, shutdown));

    unsafe fn install_hotkey(hwnd: HWND, hinst: HINSTANCE, spec: &str) {
        unsafe {
            if ACTIVE_REG.swap(false, Ordering::SeqCst) {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
            }
            let old_hook = ACTIVE_HOOK.swap(0, Ordering::SeqCst);
            if old_hook != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(old_hook));
                HOOK_VK.store(0, Ordering::Relaxed);
                HOOK_HWND.store(0, Ordering::Relaxed);
            }

            let (mods, vk) = parse_hotkey(spec);
            if RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk).is_ok() {
                ACTIVE_REG.store(true, Ordering::SeqCst);
                klar_run_core::diag::info(&format!("registered global hotkey '{spec}'"));
            } else {
                HOOK_MODS.store(mods, Ordering::Relaxed);
                HOOK_VK.store(vk, Ordering::Relaxed);
                HOOK_HWND.store(hwnd.0, Ordering::Relaxed);
                match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hinst, 0) {
                    Ok(h) => {
                        ACTIVE_HOOK.store(h.0, Ordering::SeqCst);
                        klar_run_core::diag::info(&format!(
                            "registered global hotkey '{spec}' via WH_KEYBOARD_LL fallback"
                        ));
                    }
                    Err(e) => {
                        klar_run_core::diag::error(&format!(
                            "failed to register global hotkey '{spec}': {e}"
                        ));
                    }
                }
            }
        }
    }

    fn send_win_mask_key() {
        // Sending an unassigned virtual key (0xFF) while Win is held prevents Explorer
        // from opening the Start Menu when the user releases the Win key.
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0xFF),
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0xFF),
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ];
        // SAFETY: Standard Win32 SendInput with a stack-allocated 2-element INPUT array.
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Low-level keyboard hook fallback used only when `RegisterHotKey` fails
    /// (for example, overriding Windows built-in shortcuts like `Win+E` or `Win+R`).
    /// Does zero blocking work: posts `WM_HOTKEY` to the daemon window and swallows the key.
    unsafe extern "system" fn ll_keyboard_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            if code == HC_ACTION as i32
                && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN)
            {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
                let target_vk = HOOK_VK.load(Ordering::Relaxed);
                if !injected && target_vk != 0 && kb.vkCode == target_vk {
                    let want = HOOK_MODS.load(Ordering::Relaxed);
                    let want_alt = (want & MOD_ALT.0) != 0;
                    let want_ctrl = (want & MOD_CONTROL.0) != 0;
                    let want_shift = (want & MOD_SHIFT.0) != 0;
                    let want_win = (want & MOD_WIN.0) != 0;

                    let alt_down = GetAsyncKeyState(i32::from(VK_MENU.0)) < 0;
                    let ctrl_down = GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0;
                    let shift_down = GetAsyncKeyState(i32::from(VK_SHIFT.0)) < 0;
                    let win_down = GetAsyncKeyState(i32::from(VK_LWIN.0)) < 0
                        || GetAsyncKeyState(i32::from(VK_RWIN.0)) < 0;

                    if alt_down == want_alt
                        && ctrl_down == want_ctrl
                        && shift_down == want_shift
                        && win_down == want_win
                    {
                        if want_win {
                            send_win_mask_key();
                        }
                        let hwnd = HWND(HOOK_HWND.load(Ordering::Relaxed));
                        if hwnd.0 != 0 {
                            let _ = PostMessageW(
                                hwnd,
                                WM_HOTKEY,
                                WPARAM(HOTKEY_ID as usize),
                                LPARAM(0),
                            );
                        }
                        return LRESULT(1);
                    }
                }
            }
            CallNextHookEx(HHOOK::default(), code, wparam, lparam)
        }
    }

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
                WM_RELOAD_HOTKEY => {
                    if let Some(lock) = PENDING_HOTKEY.get()
                        && let Ok(spec) = lock.lock()
                        && !spec.is_empty()
                        && let Ok(hinst) = GetModuleHandleW(None)
                    {
                        install_hotkey(hwnd, hinst.into(), &spec);
                        let mut tip = [0u16; 128];
                        for (dst, src) in tip
                            .iter_mut()
                            .zip(format!("Klar Run ({})", *spec).encode_utf16())
                        {
                            *dst = src;
                        }
                        let nid = NOTIFYICONDATAW {
                            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                            hWnd: hwnd,
                            uID: 1,
                            uFlags: NIF_TIP,
                            szTip: tip,
                            ..Default::default()
                        };
                        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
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

        TRAY_HWND.store(hwnd.0, Ordering::SeqCst);
        install_hotkey(hwnd, hinst, hotkey_spec);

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

        TRAY_HWND.store(0, Ordering::SeqCst);
        if ACTIVE_REG.swap(false, Ordering::SeqCst) {
            let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
        }
        let old_hook = ACTIVE_HOOK.swap(0, Ordering::SeqCst);
        if old_hook != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(old_hook));
            HOOK_VK.store(0, Ordering::Relaxed);
            HOOK_HWND.store(0, Ordering::Relaxed);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}
