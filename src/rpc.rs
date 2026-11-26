//! Minimal Solana JSON-RPC client.
//!
//! HTTPS goes through a pluggable [`Transport`]. The default shells out to the
//! system `curl` (present on macOS, Linux and Windows 10+), which keeps the crate
//! dependency-free and inherits the user's proxy and CA settings for free.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::codec::{b64_decode, bs58_encode, Pubkey};
use crate::json::Json;
use crate::{Error, Result};

pub trait Transport: Send + Sync {
    fn post(&self, url: &str, body: &str) -> Result<String>;
}

pub struct CurlTransport {
    pub timeout: Duration,
}

impl Default for CurlTransport {
    fn default() -> Self {
        CurlTransport { timeout: Duration::from_secs(30) }
    }
}

impl Transport for CurlTransport {
    fn post(&self, url: &str, body: &str) -> Result<String> {
        let mut child = Command::new("curl")
            .args(["-sS", "--fail-with-body", "--compressed", "-X", "POST"])
            .args(["-H", "content-type: application/json"])
            .args(["--max-time", &self.timeout.as_secs().max(1).to_string()])
            .args(["--data-binary", "@-", "--", url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::new(format!("could not run curl: {e}")))?;
        child.stdin.take().expect("piped").write_all(body.as_bytes())?;
        let out = child.wait_with_output()?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let detail = if stdout.trim().is_empty() { err.trim().to_string() } else { stdout.trim().to_string() };
            return Err(Error::new(format!("RPC request failed: {}", truncate(&detail, 300))));
        }
        Ok(stdout)
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}

/// `getProgramAccounts` filters.
#[derive(Clone, Debug)]
pub enum Filter {
    DataSize(usize),
    Memcmp { offset: usize, bytes: Vec<u8> },
}

impl Filter {
    fn to_json(&self) -> Json {
        match self {
            Filter::DataSize(n) => Json::obj().with("dataSize", Json::num(n)),
            Filter::Memcmp { offset, bytes } => Json::obj().with(
                "memcmp",
                Json::obj().with("offset", Json::num(offset)).with("bytes", Json::str(bs58_encode(bytes))),
            ),
        }
    }
}

pub struct RpcClient {
    pub url: String,
    transport: Box<dyn Transport>,
    next_id: AtomicU64,
}

impl RpcClient {
    pub fn new(url: impl Into<String>, transport: Box<dyn Transport>) -> RpcClient {
        RpcClient { url: url.into(), transport, next_id: AtomicU64::new(1) }
    }

    pub fn call(&self, method: &str, params: Json) -> Result<Json> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = Json::obj()
            .with("jsonrpc", Json::str("2.0"))
            .with("id", Json::num(id))
            .with("method", Json::str(method))
            .with("params", params);
        let text = self.transport.post(&self.url, &body.to_string())?;
        let reply = Json::parse(&text)
            .map_err(|e| Error::new(format!("RPC returned invalid JSON ({e}): {}", truncate(&text, 200))))?;
        if let Some(err) = reply.get("error") {
            let msg = err.get("message").and_then(Json::as_str).unwrap_or("unknown error");
            return Err(Error::new(format!("RPC {method} error: {msg}")));
        }
        reply.get("result").cloned().ok_or_else(|| Error::new(format!("RPC {method}: no result")))
    }

    pub fn get_slot(&self) -> Result<u64> {
        self.call("getSlot", Json::Array(vec![Json::obj().with("commitment", Json::str("confirmed"))]))?
            .as_u64()
            .ok_or_else(|| Error::new("getSlot: bad result"))
    }

    pub fn get_multiple_accounts(&self, keys: &[Pubkey]) -> Result<Vec<Option<Vec<u8>>>> {
        let mut out = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(100) {
            let params = Json::Array(vec![
                Json::Array(chunk.iter().map(|k| Json::str(k.to_string())).collect()),
                Json::obj().with("encoding", Json::str("base64")).with("commitment", Json::str("confirmed")),
            ]);
            let result = self.call("getMultipleAccounts", params)?;
            let values = result
                .get("value")
                .and_then(Json::as_array)
                .ok_or_else(|| Error::new("getMultipleAccounts: bad result"))?;
            for v in values {
                out.push(if v.is_null() { None } else { Some(account_data(v)?) });
            }
        }
        Ok(out)
    }

    pub fn get_account(&self, key: &Pubkey) -> Result<Option<Vec<u8>>> {
        Ok(self.get_multiple_accounts(std::slice::from_ref(key))?.pop().flatten())
    }

    pub fn get_program_accounts(&self, program: &Pubkey, filters: &[Filter]) -> Result<Vec<(Pubkey, Vec<u8>)>> {
        let config = Json::obj()
            .with("encoding", Json::str("base64"))
            .with("commitment", Json::str("confirmed"))
            .with("filters", Json::Array(filters.iter().map(Filter::to_json).collect()));
        let result = self.call("getProgramAccounts", Json::Array(vec![Json::str(program.to_string()), config]))?;
        let items = result.as_array().ok_or_else(|| Error::new("getProgramAccounts: bad result"))?;
        items
            .iter()
            .map(|item| {
                let key = item
                    .get("pubkey")
                    .and_then(Json::as_str)
                    .ok_or_else(|| Error::new("getProgramAccounts: missing pubkey"))?;
                let account = item.get("account").ok_or_else(|| Error::new("getProgramAccounts: missing account"))?;
                Ok((Pubkey::parse(key).map_err(Error::new)?, account_data(account)?))
            })
            .collect()
    }
}

fn account_data(account: &Json) -> Result<Vec<u8>> {
    let data = account.get("data").and_then(Json::as_array).ok_or_else(|| Error::new("account without data"))?;
    let b64 = data.first().and_then(Json::as_str).ok_or_else(|| Error::new("account data is not base64"))?;
    b64_decode(b64).ok_or_else(|| Error::new("account data is not valid base64"))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Replays canned responses and records requests.
    pub struct FakeTransport {
        pub replies: Mutex<Vec<String>>,
        pub requests: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        pub fn new(replies: Vec<&str>) -> FakeTransport {
            FakeTransport {
                replies: Mutex::new(replies.into_iter().rev().map(String::from).collect()),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl Transport for std::sync::Arc<FakeTransport> {
        fn post(&self, _url: &str, body: &str) -> Result<String> {
            self.requests.lock().unwrap().push(body.to_string());
            self.replies.lock().unwrap().pop().ok_or_else(|| Error::new("no canned reply"))
        }
    }

    #[test]
    fn get_program_accounts_builds_filters_and_decodes() {
        let fake = std::sync::Arc::new(FakeTransport::new(vec![
            r#"{"jsonrpc":"2.0","id":1,"result":[{"pubkey":"11111111111111111111111111111111","account":{"data":["AQID","base64"]}}]}"#,
        ]));
        let rpc = RpcClient::new("http://x", Box::new(fake.clone()));
        let got = rpc
            .get_program_accounts(
                &Pubkey::default(),
                &[Filter::DataSize(3), Filter::Memcmp { offset: 8, bytes: vec![0, 0, 1] }],
            )
            .unwrap();
        assert_eq!(got, vec![(Pubkey::default(), vec![1, 2, 3])]);
        let req = Json::parse(&fake.requests.lock().unwrap()[0]).unwrap();
        assert_eq!(req.get("method").unwrap().as_str(), Some("getProgramAccounts"));
        let filters = req.get("params").unwrap().as_array().unwrap()[1].get("filters").unwrap().to_string();
        assert_eq!(filters, r#"[{"dataSize":3},{"memcmp":{"offset":8,"bytes":"112"}}]"#);
    }

    #[test]
    fn rpc_errors_surface_the_message() {
        let fake = std::sync::Arc::new(FakeTransport::new(vec![
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32010,"message":"excluded from account secondary indexes"}}"#,
        ]));
        let rpc = RpcClient::new("http://x", Box::new(fake));
        let err = rpc.get_slot().unwrap_err();
        assert!(err.0.contains("excluded from account secondary indexes"), "{err}");
    }

    #[test]
    fn multiple_accounts_handles_missing() {
        let fake = std::sync::Arc::new(FakeTransport::new(vec![
            r#"{"jsonrpc":"2.0","id":1,"result":{"context":{"slot":1},"value":[null,{"data":["AA==","base64"]}]}}"#,
        ]));
        let rpc = RpcClient::new("http://x", Box::new(fake));
        let got = rpc.get_multiple_accounts(&[Pubkey::default(), Pubkey::default()]).unwrap();
        assert_eq!(got, vec![None, Some(vec![0])]);
    }
}
