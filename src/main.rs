use std::io::{self, BufReader};
use std::process::ExitCode;

use solana_perps_mcp::json::Json;
use solana_perps_mcp::mcp::Server;
use solana_perps_mcp::rpc::{CurlTransport, RpcClient};
use solana_perps_mcp::source::{FixtureSource, RpcSource, Source};
use solana_perps_mcp::tools::Tools;

const DEFAULT_RPC: &str = "https://api.mainnet-beta.solana.com";

const USAGE: &str = "solana-perps-mcp — risk-aware, read-only Solana perps tools for AI agents

USAGE:
    solana-perps-mcp [OPTIONS] [COMMAND]

COMMANDS:
    serve                          Run the MCP server on stdio (default)
    markets [perp|spot|all] [Q]    List markets, optionally filtered by name
    account <ADDRESS> [SUB_ID]     Risk report for a wallet or Drift user account
    call <TOOL> <JSON_ARGS>        Call any MCP tool from the shell
    tools                          Print the MCP tool definitions

OPTIONS:
    --rpc <URL>        Solana RPC (env SOLANA_RPC_URL, default public mainnet).
                       Needs getProgramAccounts; a dedicated RPC is recommended.
    --fixtures <DIR>   Read accounts from *.b64 dumps instead of RPC
    -h, --help         Show this help
    -V, --version      Show version";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut rpc = std::env::var("SOLANA_RPC_URL").ok().filter(|s| !s.is_empty());
    let mut fixtures: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("solana-perps-mcp {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--rpc" | "--fixtures" => {
                let Some(value) = args.get(i + 1).cloned() else {
                    eprintln!("error: {} needs a value", args[i]);
                    return ExitCode::from(2);
                };
                if args[i] == "--rpc" {
                    rpc = Some(value);
                } else {
                    fixtures = Some(value);
                }
                args.drain(i..i + 2);
            }
            _ => i += 1,
        }
    }

    let source: Box<dyn Source> = match fixtures {
        Some(dir) => match FixtureSource::load(&dir) {
            Ok(s) => Box::new(s),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => Box::new(RpcSource::new(RpcClient::new(
            rpc.unwrap_or_else(|| DEFAULT_RPC.into()),
            Box::new(CurlTransport::default()),
        ))),
    };
    let tools = Tools::new(source);

    let command = args.first().map(String::as_str).unwrap_or("serve");
    let result = match command {
        "serve" => {
            eprintln!(
                "solana-perps-mcp {} serving MCP on stdio ({})",
                env!("CARGO_PKG_VERSION"),
                tools.source.describe()
            );
            let server = Server::new(tools);
            return match server.run(BufReader::new(io::stdin().lock()), io::stdout().lock()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        "tools" => Ok(Tools::<Box<dyn Source>>::definitions()),
        "markets" => {
            let mut a = Json::obj().with("kind", Json::str(args.get(1).map(String::as_str).unwrap_or("perp")));
            if let Some(q) = args.get(2) {
                a.set("query", Json::str(q.as_str()));
            }
            tools.call("list_markets", &a)
        }
        "account" => match args.get(1) {
            None => Err(solana_perps_mcp::Error::new("usage: account <ADDRESS> [SUB_ID]")),
            Some(addr) => {
                let mut a = Json::obj().with("account", Json::str(addr.as_str()));
                if let Some(sub) = args.get(2) {
                    a.set("sub_account_id", Json::Number(sub.clone()));
                }
                tools.call("get_account", &a)
            }
        },
        "call" => match (args.get(1), args.get(2)) {
            (Some(tool), Some(raw)) => Json::parse(raw).map_err(Into::into).and_then(|a| tools.call(tool, &a)),
            (Some(tool), None) => tools.call(tool, &Json::obj()),
            _ => Err(solana_perps_mcp::Error::new("usage: call <TOOL> <JSON_ARGS>")),
        },
        other => {
            eprintln!("error: unknown command '{other}'\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(v) => {
            println!("{}", v.to_pretty());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
