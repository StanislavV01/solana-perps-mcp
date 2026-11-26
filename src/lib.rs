//! solana-perps-mcp: risk-aware, read-only eyes on Solana perps for AI agents.
//!
//! The crate has no dependencies. Account layouts are generated from the Drift
//! IDL, the margin math is a line-by-line port of Drift's on-chain code, and the
//! MCP server speaks JSON-RPC 2.0 over stdio.

pub mod codec;
pub mod drift;
pub mod json;
pub mod mcp;
pub mod risk;
pub mod rpc;
pub mod source;
pub mod tools;

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl Error {
    pub fn new<S: Into<String>>(s: S) -> Error {
        Error(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<json::ParseError> for Error {
    fn from(e: json::ParseError) -> Error {
        Error(e.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
