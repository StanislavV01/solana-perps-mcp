//! End-to-end checks on real Drift mainnet accounts (dumps taken from the
//! protocol-v2 test-suite, see tests/fixtures/README.md).

use solana_perps_mcp::codec::Pubkey;
use solana_perps_mcp::drift::accounts::MarginMode;
use solana_perps_mcp::drift::math::MarginRequirementType;
use solana_perps_mcp::json::Json;
use solana_perps_mcp::mcp::Server;
use solana_perps_mcp::risk::{self, Prices};
use solana_perps_mcp::source::{FixtureSource, Source};
use solana_perps_mcp::tools::Tools;

fn load(set: &str) -> (FixtureSource, Pubkey) {
    let src = FixtureSource::load(format!("{}/tests/fixtures/{set}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let addr = src.user_addresses()[0];
    (src, addr)
}

fn num(v: &Json, path: &[&str]) -> f64 {
    let mut cur = v;
    for p in path {
        cur = cur.get(p).unwrap_or_else(|| panic!("missing {p} in {}", v.to_pretty()));
    }
    cur.as_f64().unwrap()
}

#[test]
fn decodes_btc_jup_high_leverage_account() {
    let (src, addr) = load("swift");
    let user = src.user(&addr).unwrap();
    assert_eq!(user.authority.to_string(), "7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc");
    assert_eq!(user.name, "Main Account");
    assert_eq!(user.margin_mode, MarginMode::HighLeverage);
    let open: Vec<_> = user.perp_positions.iter().filter(|p| p.base_asset_amount != 0).collect();
    assert_eq!(open.len(), 2);
    assert_eq!(open.iter().map(|p| p.base_asset_amount).collect::<Vec<_>>(), vec![300_000_000, 20_000_000_000_000]);
    let m = src.markets().unwrap();
    assert_eq!(m.perp(1).unwrap().name, "BTC-PERP");
    assert_eq!(m.spot(0).unwrap().name, "USDC");
}

#[test]
fn liquidation_price_is_the_exact_maintenance_boundary() {
    let (src, addr) = load("swift");
    let user = src.user(&addr).unwrap();
    let markets = src.markets().unwrap();
    let prices = Prices::default();
    for market_index in [1u16, 24] {
        let m = markets.perp(market_index).unwrap();
        let liq = risk::liquidation_price(&user, &markets, &prices, market_index).unwrap().unwrap();
        assert!(liq < m.last_oracle_price, "longs liquidate below the current price");
        let free_at = |px: i64| {
            let mut p = prices.clone();
            p.set(m.oracle, px);
            risk::margin_calculation(&user, &markets, &p, MarginRequirementType::Maintenance).unwrap().free_collateral()
        };
        assert!(free_at(liq) >= 0, "solvent at the reported price");
        assert!(free_at(liq - 1) < 0, "liquidatable one tick lower");
    }
}

#[test]
fn liquidated_fixtures_are_flagged() {
    // Both accounts were liquidated in Drift's own tests.
    for set in ["liq_perp", "liq_spot"] {
        let (src, addr) = load(set);
        let tools = Tools::new(src);
        let report = tools.call("get_account", &Json::obj().with("account", Json::str(addr.to_string()))).unwrap();
        assert_eq!(report.get("summary").unwrap().get("liquidatable"), Some(&Json::Bool(true)), "{set}");
        assert_eq!(num(&report, &["summary", "health_pct"]), 0.0, "{set}");
    }
}

#[test]
fn account_resolves_from_wallet_authority() {
    let (src, _) = load("swift");
    let tools = Tools::new(src);
    let by_wallet = tools
        .call("get_account", &Json::obj().with("account", Json::str("7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc")))
        .unwrap();
    assert_eq!(by_wallet.get("name").unwrap().as_str(), Some("Main Account"));
    let err = tools
        .call(
            "get_account",
            &Json::obj()
                .with("account", Json::str("7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc"))
                .with("sub_account_id", Json::num(3)),
        )
        .unwrap_err();
    assert!(err.0.contains("no sub-account 3"), "{err}");
}

#[test]
fn simulate_closing_a_position_improves_health() {
    let (src, addr) = load("swift");
    let tools = Tools::new(src);
    let args =
        Json::parse(&format!(r#"{{"account":"{addr}","changes":[{{"type":"trade","market":"JUP","size":-20000}}]}}"#))
            .unwrap();
    let out = tools.call("simulate", &args).unwrap();
    let before = num(&out, &["before", "health_pct"]);
    let after = num(&out, &["after", "health_pct"]);
    assert!(after > before, "closing JUP should raise health: {before} -> {after}");
    assert_eq!(out.get("verdict").unwrap().get("risk_reducing"), Some(&Json::Bool(true)));
}

#[test]
fn simulate_rejects_an_oversized_trade_and_a_crash_liquidates() {
    let (src, addr) = load("swift");
    let tools = Tools::new(src);
    let big = Json::parse(&format!(
        r#"{{"account":"{addr}","changes":[{{"type":"trade","market":"BTC-PERP","size":"1"}}]}}"#
    ))
    .unwrap();
    let out = tools.call("simulate", &big).unwrap();
    assert_eq!(out.get("verdict").unwrap().get("would_be_accepted"), Some(&Json::Bool(false)));

    let crash = Json::parse(&format!(
        r#"{{"account":"{addr}","changes":[{{"type":"price","market":"BTC","change_pct":-10}}]}}"#
    ))
    .unwrap();
    let out = tools.call("simulate", &crash).unwrap();
    assert_eq!(out.get("verdict").unwrap().get("liquidatable"), Some(&Json::Bool(true)));
}

#[test]
fn stress_test_is_monotonic_for_a_long_book() {
    let (src, addr) = load("swift");
    let tools = Tools::new(src);
    let out = tools.call("stress_test", &Json::obj().with("account", Json::str(addr.to_string()))).unwrap();
    let rows = out.get("rows").unwrap().as_array().unwrap();
    let collateral: Vec<f64> = rows.iter().map(|r| r.get("total_collateral_usd").unwrap().as_f64().unwrap()).collect();
    assert!(collateral.windows(2).all(|w| w[0] <= w[1]), "{collateral:?}");
    assert_eq!(rows.first().unwrap().get("liquidatable"), Some(&Json::Bool(true)));
    assert_eq!(
        rows.iter().find(|r| r.get("move_pct").unwrap().as_f64() == Some(0.0)).unwrap().get("liquidatable"),
        Some(&Json::Bool(false))
    );
}

#[test]
fn mcp_session_over_the_wire() {
    let (src, addr) = load("swift");
    let server = Server::new(Tools::new(src));
    let liq_call = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"liquidation_price","arguments":{{"account":"{addr}","market":"BTC"}}}}}}"#
    );
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        liq_call.as_str(),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_account","arguments":{"account":"not-base58!"}}}"#,
    ]
    .join("\n");
    let mut out = Vec::new();
    server.run(input.as_bytes(), &mut out).unwrap();
    let replies: Vec<Json> = String::from_utf8(out).unwrap().lines().map(|l| Json::parse(l).unwrap()).collect();
    assert_eq!(replies.len(), 4, "the notification gets no reply");
    assert_eq!(replies[0].get("result").unwrap().get("protocolVersion").unwrap().as_str(), Some("2025-06-18"));
    assert_eq!(replies[1].get("result").unwrap().get("tools").unwrap().as_array().unwrap().len(), 5);
    let liq = replies[2].get("result").unwrap().get("structuredContent").unwrap();
    assert_eq!(liq.get("market").unwrap().as_str(), Some("BTC-PERP"));
    assert!(liq.get("liquidation_price").unwrap().as_f64().unwrap() > 90_000.0);
    let bad = replies[3].get("result").unwrap();
    assert_eq!(bad.get("isError"), Some(&Json::Bool(true)));
}

#[test]
fn protocol_errors() {
    let (src, _) = load("swift");
    let server = Server::new(Tools::new(src));
    let reply = |s: &str| server.handle(s).unwrap();
    assert_eq!(reply("{not json").get("error").unwrap().get("code").unwrap().as_i128(), Some(-32700));
    assert_eq!(reply("[]").get("error").unwrap().get("code").unwrap().as_i128(), Some(-32600));
    assert_eq!(
        reply(r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#).get("error").unwrap().get("code").unwrap().as_i128(),
        Some(-32601)
    );
    assert_eq!(
        reply(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sign_tx"}}"#)
            .get("error")
            .unwrap()
            .get("code")
            .unwrap()
            .as_i128(),
        Some(-32602)
    );
    // unknown protocol version falls back to the latest we speak
    let init = reply(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#);
    assert_eq!(init.get("result").unwrap().get("protocolVersion").unwrap().as_str(), Some("2025-06-18"));
}
