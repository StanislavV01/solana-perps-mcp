//! Model Context Protocol server over stdio (newline-delimited JSON-RPC 2.0).

use std::io::{BufRead, Write};

use crate::json::Json;
use crate::source::Source;
use crate::tools::Tools;

pub const SUPPORTED_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Read-only risk tools for Drift perps on Solana. Typical flow: list_markets to find names, \
get_account for a wallet or Drift user account, then simulate before suggesting any trade or withdrawal so the user \
sees how health and liquidation prices change. Prices are the last oracle prices Drift cached on-chain. These tools never \
sign or send transactions.";

pub struct Server<S: Source> {
    tools: Tools<S>,
}

impl<S: Source> Server<S> {
    pub fn new(tools: Tools<S>) -> Self {
        Server { tools }
    }

    /// Handle one incoming message; `None` for notifications.
    pub fn handle(&self, line: &str) -> Option<Json> {
        let msg = match Json::parse(line) {
            Ok(m) => m,
            Err(e) => return Some(error(Json::Null, -32700, &format!("parse error: {e}"))),
        };
        if !matches!(msg, Json::Object(_)) {
            return Some(error(Json::Null, -32600, "expected a single JSON-RPC request object"));
        }
        let id = msg.get("id").cloned();
        let method = match msg.get("method").and_then(Json::as_str) {
            Some(m) => m,
            // a response to something we never send, or garbage
            None => return id.map(|id| error(id, -32600, "missing method")),
        };
        let id = id?; // notifications get no reply
        let params = msg.get("params").cloned().unwrap_or_else(Json::obj);
        Some(match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Json::as_str).unwrap_or("");
                let version = if SUPPORTED_VERSIONS.contains(&requested) { requested } else { SUPPORTED_VERSIONS[0] };
                ok(
                    id,
                    Json::obj()
                        .with("protocolVersion", Json::str(version))
                        .with(
                            "capabilities",
                            Json::obj().with("tools", Json::obj().with("listChanged", Json::Bool(false))),
                        )
                        .with(
                            "serverInfo",
                            Json::obj()
                                .with("name", Json::str("solana-perps-mcp"))
                                .with("title", Json::str("Solana Perps Risk"))
                                .with("version", Json::str(env!("CARGO_PKG_VERSION"))),
                        )
                        .with("instructions", Json::str(INSTRUCTIONS)),
                )
            }
            "ping" => ok(id, Json::obj()),
            "tools/list" => ok(id, Json::obj().with("tools", Tools::<S>::definitions())),
            "tools/call" => {
                let name = match params.get("name").and_then(Json::as_str) {
                    Some(n) => n,
                    None => return Some(error(id, -32602, "tools/call needs a tool name")),
                };
                if !Tools::<S>::definitions()
                    .as_array()
                    .unwrap_or(&[])
                    .iter()
                    .any(|t| t.get("name").and_then(Json::as_str) == Some(name))
                {
                    return Some(error(id, -32602, &format!("unknown tool '{name}'")));
                }
                let args = params.get("arguments").cloned().unwrap_or_else(Json::obj);
                match self.tools.call(name, &args) {
                    Ok(result) => ok(
                        id,
                        Json::obj()
                            .with(
                                "content",
                                Json::Array(vec![Json::obj()
                                    .with("type", Json::str("text"))
                                    .with("text", Json::str(result.to_pretty()))]),
                            )
                            .with("structuredContent", result)
                            .with("isError", Json::Bool(false)),
                    ),
                    // Tool failures are results the model can read and recover from.
                    Err(e) => ok(
                        id,
                        Json::obj()
                            .with(
                                "content",
                                Json::Array(vec![Json::obj()
                                    .with("type", Json::str("text"))
                                    .with("text", Json::str(format!("Error: {e}")))]),
                            )
                            .with("isError", Json::Bool(true)),
                    ),
                }
            }
            other => error(id, -32601, &format!("method not found: {other}")),
        })
    }

    /// Serve until stdin closes.
    pub fn run(&self, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle(&line) {
                writeln!(output, "{reply}")?;
                output.flush()?;
            }
        }
        Ok(())
    }
}

fn ok(id: Json, result: Json) -> Json {
    Json::obj().with("jsonrpc", Json::str("2.0")).with("id", id).with("result", result)
}

fn error(id: Json, code: i64, message: &str) -> Json {
    Json::obj()
        .with("jsonrpc", Json::str("2.0"))
        .with("id", id)
        .with("error", Json::obj().with("code", Json::num(code)).with("message", Json::str(message)))
}
