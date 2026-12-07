#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod autostart;
mod daemon;
mod tray;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use klar_run_core::{FrecencyStore, RpcRequest, RunConfig, SearchIndex, call_daemon, diag};
use klar_run_gui::GuiConfig;

#[cfg(target_os = "windows")]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    // SAFETY: Standard Win32 kernel32 call; no-op when launched without a parent console.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "klar-run",
    version,
    about = "Klar Run — lightweight, zero-telemetry app & fuzzy file launcher"
)]
struct Cli {
    /// Optional initial search query when launching the popup
    query: Option<String>,

    /// Run as a lightweight background tray + global hotkey + index daemon
    #[arg(long)]
    daemon: bool,

    /// Do not auto-start the background daemon when opening the popup
    #[arg(long)]
    no_daemon: bool,

    /// Disable diagnostic file logging
    #[arg(long, global = true)]
    no_log: bool,

    /// Write diagnostic logs to a custom path
    #[arg(long, global = true, value_name = "PATH")]
    log: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Debug, Subcommand)]
enum Sub {
    /// Run a fuzzy query and print top matches to stdout
    Query {
        text: String,
        #[arg(long, default_value_t = 12)]
        limit: usize,
    },
    /// Rebuild the application + opted-in folder index now
    Reindex,
    /// Opt a directory into fuzzy file search
    AddDir {
        path: PathBuf,
        #[arg(long, default_value_t = 6)]
        depth: usize,
    },
    /// Remove a directory from fuzzy file search
    RemoveDir { path: PathBuf },
    /// List currently opted-in indexed directories
    ListDirs,
    /// Manage OS startup auto-launch for the daemon (on / off / status)
    Autostart {
        #[arg(value_parser = ["on", "off", "status"])]
        mode: Option<String>,
    },
}

fn main() -> ExitCode {
    #[cfg(target_os = "windows")]
    attach_parent_console();

    let cli = Cli::parse();

    if !cli.no_log
        && let Some(log_path) = cli.log.or_else(diag::default_log_path)
    {
        let _ = diag::init(&log_path);
        diag::info(&format!(
            "startup version={} os={} daemon={}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            cli.daemon
        ));
    }

    if cli.daemon {
        return match daemon::run_daemon() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                diag::error(&format!("daemon error: {e}"));
                eprintln!("klar-run daemon: {e}");
                ExitCode::FAILURE
            }
        };
    }

    match cli.command {
        Some(Sub::Query { text, limit }) => run_query(&text, limit),
        Some(Sub::Reindex) => run_reindex(),
        Some(Sub::AddDir { path, depth }) => run_add_dir(path, depth),
        Some(Sub::RemoveDir { path }) => run_remove_dir(path),
        Some(Sub::ListDirs) => run_list_dirs(),
        Some(Sub::Autostart { mode }) => run_autostart(mode.as_deref()),
        None => {
            if !cli.no_daemon {
                ensure_daemon_background();
            }
            let cfg = GuiConfig {
                initial_query: cli.query,
            };
            if let Err(e) = klar_run_gui::run(cfg) {
                diag::error(&format!("gui exited with error: {e}"));
                eprintln!("klar-run: {e}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
    }
}

fn ensure_daemon_background() {
    std::thread::spawn(|| {
        if call_daemon(RpcRequest::Status).is_ok() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        if let Err(e) = cmd.spawn() {
            diag::error(&format!("failed to auto-start daemon: {e}"));
        } else {
            diag::info("auto-started background daemon");
        }
    });
}

fn run_query(text: &str, limit: usize) -> ExitCode {
    let cfg = RunConfig::default_config_path()
        .as_deref()
        .map(RunConfig::load_or_default)
        .unwrap_or_default();
    let idx_path = SearchIndex::default_cache_path();
    let mut index = idx_path
        .as_deref()
        .map(SearchIndex::load_or_default)
        .unwrap_or_default();
    if index.is_empty() {
        index = SearchIndex::build(&cfg);
        if let Some(ref p) = idx_path {
            let _ = index.save(p);
        }
    }
    let frec = FrecencyStore::default_path()
        .as_deref()
        .map(FrecencyStore::load_or_default)
        .unwrap_or_default();
    for hit in index.search(text, &frec, limit) {
        println!(
            "[{}] {}  ({})",
            hit.entry.kind.badge(),
            hit.entry.name,
            hit.entry.target.display()
        );
    }
    ExitCode::SUCCESS
}

fn run_reindex() -> ExitCode {
    let cfg = RunConfig::default_config_path()
        .as_deref()
        .map(RunConfig::load_or_default)
        .unwrap_or_default();
    let index = SearchIndex::build(&cfg);
    if let Some(p) = SearchIndex::default_cache_path()
        && let Err(e) = index.save(&p)
    {
        eprintln!("klar-run: failed to save index: {e}");
        return ExitCode::FAILURE;
    }
    let _ = call_daemon(RpcRequest::Reindex);
    println!("Indexed {} items.", index.len());
    ExitCode::SUCCESS
}

fn run_add_dir(path: PathBuf, depth: usize) -> ExitCode {
    let Some(cfg_path) = RunConfig::default_config_path() else {
        eprintln!("klar-run: could not resolve config path");
        return ExitCode::FAILURE;
    };
    let mut cfg = RunConfig::load_or_default(&cfg_path);
    if cfg.add_dir(path.clone(), depth) {
        if let Err(e) = cfg.save(&cfg_path) {
            eprintln!("klar-run: {e}");
            return ExitCode::FAILURE;
        }
        println!("Added {} (max depth {depth}).", path.display());
        let _ = run_reindex();
    } else {
        println!("Already indexed: {}", path.display());
    }
    ExitCode::SUCCESS
}

fn run_remove_dir(path: PathBuf) -> ExitCode {
    let Some(cfg_path) = RunConfig::default_config_path() else {
        eprintln!("klar-run: could not resolve config path");
        return ExitCode::FAILURE;
    };
    let mut cfg = RunConfig::load_or_default(&cfg_path);
    if cfg.remove_dir(&path) {
        if let Err(e) = cfg.save(&cfg_path) {
            eprintln!("klar-run: {e}");
            return ExitCode::FAILURE;
        }
        println!("Removed {}.", path.display());
        let _ = run_reindex();
    } else {
        println!("Not in indexed dirs: {}", path.display());
    }
    ExitCode::SUCCESS
}

fn run_list_dirs() -> ExitCode {
    let cfg = RunConfig::default_config_path()
        .as_deref()
        .map(RunConfig::load_or_default)
        .unwrap_or_default();
    if cfg.indexed_dirs.is_empty() {
        println!(
            "No directories opted in yet. Use `klar-run add-dir <PATH>` or click Folders in the popup."
        );
    } else {
        for d in &cfg.indexed_dirs {
            println!("{} (max depth {})", d.path.display(), d.max_depth);
        }
    }
    ExitCode::SUCCESS
}

fn run_autostart(mode: Option<&str>) -> ExitCode {
    match mode.unwrap_or("status") {
        "on" => match autostart::set_enabled(true) {
            Ok(()) => {
                println!("Auto-start enabled.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("klar-run: {e}");
                ExitCode::FAILURE
            }
        },
        "off" => match autostart::set_enabled(false) {
            Ok(()) => {
                println!("Auto-start disabled.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("klar-run: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            println!(
                "Auto-start: {}",
                if autostart::is_enabled() {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            ExitCode::SUCCESS
        }
    }
}
