//! Lightweight background daemon: keeps app + opt-in folder index warm in memory,
//! serves instant localhost RPC queries, refreshes periodically, and hosts the OS tray + hotkey.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use klar_run_core::{
    DaemonEndpoint, FrecencyStore, RpcEnvelope, RpcRequest, RpcResponse, RunConfig, SearchIndex,
    call_daemon, constant_time_eq, diag,
};

struct DaemonState {
    config: RwLock<RunConfig>,
    index: RwLock<SearchIndex>,
    frecency: Mutex<FrecencyStore>,
    token: String,
    reindex_signal: (Mutex<bool>, Condvar),
    shutdown: Arc<AtomicBool>,
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("CSPRNG failed: {e}"))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn spawn_popup_process() {
    if let Ok(exe) = std::env::current_exe()
        && let Ok(child) = Command::new(exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    {
        #[cfg(target_os = "windows")]
        {
            // SAFETY: Allow the newly spawned popup process to take foreground focus.
            unsafe {
                let _ =
                    windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(child.id());
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = child;
    }
}

#[cfg(target_os = "windows")]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        // SAFETY: Handle was returned by CreateMutexW and owned exclusively by this guard.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(target_os = "windows")]
fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;

    let name: Vec<u16> = "Local\\KlarRunDaemonSingleInstance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Standard Win32 named mutex for single-instance daemon enforcement.
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
        if GetLastError() == Err(ERROR_ALREADY_EXISTS.into()) {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

pub fn run_daemon() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let _instance_guard = match acquire_single_instance() {
        Some(g) => g,
        None => {
            diag::info("daemon already running (single-instance mutex)");
            return Ok(());
        }
    };

    if call_daemon(RpcRequest::Status).is_ok() {
        diag::info("daemon already running (RPC status ok)");
        return Ok(());
    }

    let cfg_path = RunConfig::default_config_path();
    let idx_path = SearchIndex::default_cache_path();
    let frec_path = FrecencyStore::default_path();

    let config = cfg_path
        .as_deref()
        .map(RunConfig::load_or_default)
        .unwrap_or_default();
    let hotkey = config.hotkey.clone();
    let cached_index = idx_path
        .as_deref()
        .map(SearchIndex::load_or_default)
        .unwrap_or_default();
    let frecency = frec_path
        .as_deref()
        .map(FrecencyStore::load_or_default)
        .unwrap_or_default();

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("failed to bind daemon RPC socket: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let token = generate_token()?;
    let endpoint = DaemonEndpoint {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    endpoint
        .save()
        .map_err(|e| format!("failed to write daemon endpoint: {e}"))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let state = Arc::new(DaemonState {
        config: RwLock::new(config),
        index: RwLock::new(cached_index),
        frecency: Mutex::new(frecency),
        token,
        reindex_signal: (Mutex::new(true), Condvar::new()),
        shutdown: Arc::clone(&shutdown),
    });

    diag::info(&format!("daemon started on 127.0.0.1:{port}"));

    // Background reindex worker (Condvar-parked, ~0% idle CPU)
    let reindex_state = Arc::clone(&state);
    let reindex_cfg_path = cfg_path.clone();
    let reindex_idx_path = idx_path.clone();
    thread::Builder::new()
        .name("klar-run-reindex".to_owned())
        .spawn(move || {
            loop {
                if reindex_state.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                // Clear trigger BEFORE building so any Reindex arriving mid-build isn't lost.
                let (lock, cvar) = &reindex_state.reindex_signal;
                if let Ok(mut triggered) = lock.lock() {
                    *triggered = false;
                }
                let cfg = reindex_cfg_path
                    .as_deref()
                    .map(RunConfig::load_or_default)
                    .unwrap_or_default();
                let interval = Duration::from_secs(cfg.reindex_interval_secs.max(30));
                if let Ok(mut w) = reindex_state.config.write() {
                    *w = cfg.clone();
                }
                let fresh = SearchIndex::build(&cfg);
                let count = fresh.len();
                if let Some(ref p) = reindex_idx_path {
                    let _ = fresh.save(p);
                }
                if let Ok(mut w) = reindex_state.index.write() {
                    *w = fresh;
                }
                diag::info(&format!("daemon reindexed {count} entries"));

                if let Ok(triggered) = lock.lock() {
                    let _ = cvar.wait_timeout_while(triggered, interval, |t| {
                        !*t && !reindex_state.shutdown.load(Ordering::SeqCst)
                    });
                }
            }
        })
        .map_err(|e| format!("failed to spawn reindex thread: {e}"))?;

    // RPC accept loop
    let rpc_state = Arc::clone(&state);
    let rpc_frec_path = frec_path.clone();
    thread::Builder::new()
        .name("klar-run-rpc".to_owned())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if rpc_state.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let st = Arc::clone(&rpc_state);
                let fp = rpc_frec_path.clone();
                let _ = thread::Builder::new()
                    .name("klar-run-rpc-req".to_owned())
                    .spawn(move || handle_client(stream, &st, fp.as_deref()));
            }
        })
        .map_err(|e| format!("failed to spawn RPC thread: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        let reindex_trigger = Arc::clone(&state);
        let res = crate::tray::run_tray_and_hotkey(
            &hotkey,
            Arc::clone(&shutdown),
            crate::tray::TrayCallbacks {
                on_open: Box::new(spawn_popup_process),
                on_reindex: Box::new(move || trigger_reindex(&reindex_trigger)),
                on_toggle_autostart: Box::new(|| {
                    let next = !crate::autostart::is_enabled();
                    let _ = crate::autostart::set_enabled(next);
                    crate::autostart::is_enabled()
                }),
                is_autostart: Box::new(crate::autostart::is_enabled),
                on_quit: Box::new(|| {
                    DaemonEndpoint::remove();
                }),
            },
        );
        shutdown.store(true, Ordering::SeqCst);
        trigger_reindex(&state);
        DaemonEndpoint::remove();
        res
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hotkey;
        let _ = spawn_popup_process;
        while !shutdown.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(1));
        }
        DaemonEndpoint::remove();
        Ok(())
    }
}

fn trigger_reindex(state: &DaemonState) {
    let (lock, cvar) = &state.reindex_signal;
    if let Ok(mut triggered) = lock.lock() {
        *triggered = true;
        cvar.notify_all();
    }
}

fn handle_client(mut stream: TcpStream, state: &DaemonState, frec_path: Option<&std::path::Path>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    })
    .take(64 * 1024);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let resp = match serde_json::from_str::<RpcEnvelope>(line.trim()) {
        Ok(env) if constant_time_eq(env.token.as_bytes(), state.token.as_bytes()) => {
            match env.request {
                RpcRequest::Query { text, limit } => {
                    let idx = state.index.read().ok();
                    let frec = state.frecency.lock().ok();
                    match (idx, frec) {
                        (Some(idx), Some(frec)) => RpcResponse::Results {
                            items: idx.search(&text, &frec, limit.clamp(1, 100)),
                            indexed_count: idx.len(),
                        },
                        _ => RpcResponse::Error("state lock poisoned".to_owned()),
                    }
                }
                RpcRequest::RecordLaunch { id } => {
                    if let Ok(mut frec) = state.frecency.lock() {
                        frec.record_launch(&id);
                        if let Some(p) = frec_path {
                            let _ = frec.save(p);
                        }
                    }
                    let count = state.index.read().map(|i| i.len()).unwrap_or(0);
                    RpcResponse::Ok {
                        indexed_count: count,
                    }
                }
                RpcRequest::Reindex => {
                    trigger_reindex(state);
                    let count = state.index.read().map(|i| i.len()).unwrap_or(0);
                    RpcResponse::Ok {
                        indexed_count: count,
                    }
                }
                RpcRequest::ReloadHotkey { hotkey } => {
                    let trimmed = hotkey.trim();
                    if !trimmed.is_empty() {
                        if let Ok(mut cfg) = state.config.write() {
                            cfg.hotkey = trimmed.to_owned();
                        }
                        crate::tray::reload_hotkey(trimmed);
                    }
                    let count = state.index.read().map(|i| i.len()).unwrap_or(0);
                    RpcResponse::Ok {
                        indexed_count: count,
                    }
                }
                RpcRequest::Status => {
                    let count = state.index.read().map(|i| i.len()).unwrap_or(0);
                    RpcResponse::Ok {
                        indexed_count: count,
                    }
                }
            }
        }
        Ok(_) => RpcResponse::Error("unauthorized".to_owned()),
        Err(e) => RpcResponse::Error(format!("bad request: {e}")),
    };
    if let Ok(mut json) = serde_json::to_string(&resp) {
        json.push('\n');
        let _ = stream.write_all(json.as_bytes());
        let _ = stream.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use klar_run_core::{EntryKind, IndexEntry, call_endpoint};
    use std::path::PathBuf;

    #[test]
    fn rpc_round_trip_and_auth_rejection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = generate_token().unwrap();
        assert_eq!(token.len(), 64);

        let state = Arc::new(DaemonState {
            config: RwLock::new(RunConfig::default()),
            index: RwLock::new(SearchIndex {
                updated_unix: 1,
                entries: vec![IndexEntry {
                    id: "app:calc".to_owned(),
                    name: "Calculator".to_owned(),
                    subtitle: "Windows App".to_owned(),
                    target: PathBuf::from("calc.exe"),
                    kind: EntryKind::App,
                }],
            }),
            frecency: Mutex::new(FrecencyStore::default()),
            token: token.clone(),
            reindex_signal: (Mutex::new(false), Condvar::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
        });

        let st = Arc::clone(&state);
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(2).flatten() {
                handle_client(stream, &st, None);
            }
        });

        // Valid token returns results
        let ep = DaemonEndpoint {
            port,
            token: token.clone(),
            pid: 1,
        };
        let ok = call_endpoint(
            &ep,
            RpcRequest::Query {
                text: "calc".to_owned(),
                limit: 5,
            },
        )
        .unwrap();
        match ok {
            RpcResponse::Results {
                items,
                indexed_count,
            } => {
                assert_eq!(indexed_count, 1);
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].entry.name, "Calculator");
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // Wrong token is rejected
        let bad_ep = DaemonEndpoint {
            port,
            token: "wrong".to_owned(),
            pid: 1,
        };
        let bad = call_endpoint(&bad_ep, RpcRequest::Status).unwrap();
        assert!(matches!(bad, RpcResponse::Error(ref s) if s == "unauthorized"));
        server.join().unwrap();
    }
}
