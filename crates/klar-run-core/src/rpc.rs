//! Lightweight localhost JSON-lines RPC between the optional `klar-run --daemon`
//! and instant `klar-run` popup clients.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::RunConfig;
use crate::entry::SearchResult;
use crate::error::CoreError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

impl DaemonEndpoint {
    pub fn default_path() -> Option<PathBuf> {
        RunConfig::default_state_dir().map(|d| d.join("daemon.json"))
    }

    pub fn load() -> Option<Self> {
        let path = Self::default_path()?;
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save(&self) -> Result<(), CoreError> {
        let Some(path) = Self::default_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string(self).map_err(|e| CoreError::Serde(e.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn remove() {
        if let Some(path) = Self::default_path() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcEnvelope {
    pub token: String,
    pub request: RpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RpcRequest {
    Query { text: String, limit: usize },
    RecordLaunch { id: String },
    Reindex,
    Status,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RpcResponse {
    Results {
        items: Vec<SearchResult>,
        indexed_count: usize,
    },
    Ok {
        indexed_count: usize,
    },
    Error(String),
}

pub fn call_daemon(req: RpcRequest) -> Result<RpcResponse, CoreError> {
    let ep =
        DaemonEndpoint::load().ok_or_else(|| CoreError::Rpc("daemon not running".to_owned()))?;
    call_endpoint(&ep, req)
}

pub fn call_endpoint(ep: &DaemonEndpoint, req: RpcRequest) -> Result<RpcResponse, CoreError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(200))
        .map_err(|e| CoreError::Rpc(e.to_string()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));

    let envelope = RpcEnvelope {
        token: ep.token.clone(),
        request: req,
    };
    let mut line = serde_json::to_string(&envelope).map_err(|e| CoreError::Serde(e.to_string()))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| CoreError::Rpc(e.to_string()))?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| CoreError::Rpc(e.to_string()))?;
    serde_json::from_str(resp_line.trim()).map_err(|e| CoreError::Serde(e.to_string()))
}
