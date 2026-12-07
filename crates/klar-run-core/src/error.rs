use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Config parse error: {0}")]
    Config(String),
    #[error("Serialization error: {0}")]
    Serde(String),
    #[error("Launch error: {0}")]
    Launch(String),
    #[error("RPC error: {0}")]
    Rpc(String),
}
