//! MCP tools: what an agent can ask, and the JSON it gets back.
//!
//! Every number leaves this module as an exact decimal (no f64 round-trips for
//! money). All tools are read-only: nothing here can sign or send a transaction.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::codec::Pubkey;
use crate::drift::accounts::{BalanceType, PerpMarket, User};
use crate::drift::math::{self as dm, MarginRequirementType};
use crate::json::Json;
use crate::risk::{self, Change, MarginCalc, Markets, Prices};
use crate::source::Source;
use crate::{Error, Result};

/// Render a fixed-point integer exactly, trimming trailing zeros.
pub fn fixed(v: i128, decimals: u32) -> Json {
    let neg = v < 0;
    let a = v.unsigned_abs();
    let p = 10u128.pow(decimals);
    let mut s = format!("{}{}", if neg { "-" } else { "" }, a / p);
    let frac = a % p;
    if frac > 0 {
        let f = format!("{:0width$}", frac, width = decimals as usize);
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    Json::Number(s)
}

/// Round a fixed-point value to `keep` decimals (half away from zero) and render it.
pub fn rounded(v: i128, decimals: u32, keep: u32) -> Json {
    if keep >= decimals {
        return fixed(v, decimals);
    }
    let step = 10i128.pow(decimals - keep);
    let half = step / 2;
    let r = if v >= 0 { (v + half) / step } else { (v - half) / step };
    fixed(r, keep)
}

fn usd(v: i128) -> Json {
    rounded(v, 6, 2)
}

fn price(v: i64) -> Json {
    fixed(v as i128, 6)
}

fn pct(numer: i128, denom: i128) -> Json {
    if denom == 0 {
        return Json::Null;
    }
    // basis points of a percent, then 2 decimals
    rounded(numer * 1_000_000 / denom, 4, 2)
}

/// Parse a decimal number (JSON number or string) into fixed point, exactly.
pub fn parse_fixed(v: &Json, decimals: u32, what: &str) -> Result<i128> {
    let text = match v {
        Json::Number(n) => n.clone(),
        Json::String(s) => s.trim().to_string(),
        _ => return Err(Error::new(format!("{what} must be a number"))),
    };
    let bad = || Error::new(format!("{what}: '{text}' is not a plain decimal number"));
    let (neg, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(&text)),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.is_empty() && frac.is_empty() || !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    if frac.len() > decimals as usize {
        return Err(Error::new(format!("{what}: at most {decimals} decimal places")));
    }
    let scale = 10i128.pow(decimals);
    let i: i128 = if int.is_empty() { 0 } else { int.parse().map_err(|_| bad())? };
    let f: i128 = if frac.is_empty() {
        0
    } else {
        format!("{:0<width$}", frac, width = decimals as usize).parse().map_err(|_| bad())?
    };
    let v = i.checked_mul(scale).and_then(|x| x.checked_add(f)).ok_or_else(bad)?;
    Ok(if neg { -v } else { v })
}

fn arg<'a>(args: &'a Json, key: &str) -> Option<&'a Json> {
    args.get(key).filter(|v| !v.is_null())
}

fn arg_str<'a>(args: &'a Json, key: &str) -> Result<&'a str> {
    arg(args, key).and_then(Json::as_str).ok_or_else(|| Error::new(format!("missing string argument '{key}'")))
}

fn now_ts() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub struct Tools<S: Source> {
    pub source: S,
}

/// A user account the tools resolved, with its address.
pub struct Resolved {
    pub address: Pubkey,
    pub user: User,
}

impl<S: Source> Tools<S> {
    pub fn new(source: S) -> Self {
        Tools { source }
    }

    pub fn definitions() -> Json {
        let account = Json::obj()
            .with("type", Json::str("string"))
            .with("description", Json::str("Drift user account address, or the owner wallet address (then pick a sub-account with sub_account_id; defaults to 0)."));
        let sub = Json::obj()
            .with("type", Json::str("integer"))
            .with("minimum", Json::num(0))
            .with("description", Json::str("Sub-account id when `account` is a wallet."));
        let market = |d: &str| Json::obj().with("type", Json::str("string")).with("description", Json::str(d));
        let schema = |props: Vec<(&str, Json)>, required: &[&str]| {
            Json::obj()
                .with("type", Json::str("object"))
                .with("properties", Json::Object(props.into_iter().map(|(k, v)| (k.to_string(), v)).collect()))
                .with("required", Json::Array(required.iter().map(|r| Json::str(*r)).collect()))
                .with("additionalProperties", Json::Bool(false))
        };
        let read_only = Json::obj()
            .with("readOnlyHint", Json::Bool(true))
            .with("destructiveHint", Json::Bool(false))
            .with("openWorldHint", Json::Bool(true));
        let tool = |name: &str, title: &str, description: &str, input: Json| {
            Json::obj()
                .with("name", Json::str(name))
                .with("title", Json::str(title))
                .with("description", Json::str(description))
                .with("inputSchema", input)
                .with("annotations", read_only.clone())
        };
        let change = Json::obj()
            .with("type", Json::str("object"))
            .with("description", Json::str(
                "One hypothetical change. {\"type\":\"price\",\"market\":\"SOL\",\"price\":120} or {\"type\":\"price\",\"market\":\"SOL\",\"change_pct\":-20} moves an oracle (perp and spot markets that share it move together); {\"type\":\"trade\",\"market\":\"SOL-PERP\",\"size\":-5,\"price\":150,\"fee_bps\":5} trades base units (+ long, - short; price defaults to oracle); {\"type\":\"deposit\"|\"withdraw\",\"market\":\"USDC\",\"amount\":500} moves collateral."
            ))
            .with("properties", Json::obj()
                .with("type", Json::obj().with("type", Json::str("string")).with("enum", Json::Array(vec!["price".into(), "trade".into(), "deposit".into(), "withdraw".into()])))
                .with("market", Json::obj().with("type", Json::str("string")))
                .with("price", Json::obj().with("type", Json::Array(vec!["number".into(), "string".into()])))
                .with("change_pct", Json::obj().with("type", Json::Array(vec!["number".into(), "string".into()])))
                .with("size", Json::obj().with("type", Json::Array(vec!["number".into(), "string".into()])))
                .with("amount", Json::obj().with("type", Json::Array(vec!["number".into(), "string".into()])))
                .with("fee_bps", Json::obj().with("type", Json::Array(vec!["number".into(), "string".into()]))))
            .with("required", Json::Array(vec!["type".into(), "market".into()]));
        Json::Array(vec![
            tool(
                "list_markets",
                "List Drift markets",
                "Drift perp and spot markets with oracle price, funding (hourly and APR), open interest, max leverage and collateral weights. Use it to find market names and current conditions.",
                schema(vec![
                    ("kind", Json::obj().with("type", Json::str("string")).with("enum", Json::Array(vec!["perp".into(), "spot".into(), "all".into()])).with("default", Json::str("perp"))),
                    ("query", market("Filter by name substring, e.g. 'SOL'.")),
                ], &[]),
            ),
            tool(
                "get_account",
                "Get account risk",
                "Full risk picture of a Drift account: equity, collateral, maintenance and initial margin, free collateral, health (0-100), leverage, every perp position with entry, PnL, funding and liquidation price, and spot balances. Margin math is a port of Drift's on-chain code.",
                schema(vec![("account", account.clone()), ("sub_account_id", sub.clone())], &["account"]),
            ),
            tool(
                "liquidation_price",
                "Liquidation price",
                "Oracle price at which the account (or an isolated position) falls to maintenance margin, moving that market's oracle and every market priced off it. Returns null when no price would liquidate.",
                schema(vec![("account", account.clone()), ("sub_account_id", sub.clone()), ("market", market("Perp market, e.g. 'SOL-PERP' or 'SOL'."))], &["account", "market"]),
            ),
            tool(
                "simulate",
                "What-if simulation",
                "Apply hypothetical trades, deposits/withdrawals and price moves to an account and compare risk before vs after: health, free collateral, liquidation prices, and whether the result still meets initial margin (i.e. whether Drift would accept it). Nothing is sent on-chain.",
                schema(vec![
                    ("account", account.clone()),
                    ("sub_account_id", sub.clone()),
                    ("changes", Json::obj().with("type", Json::str("array")).with("minItems", Json::num(1)).with("items", change)),
                ], &["account", "changes"]),
            ),
            tool(
                "stress_test",
                "Price stress test",
                "Shock prices by a ladder of percentage moves and report health, free collateral and whether the account is liquidatable at each step. By default every non-USDC oracle the account touches moves together (a correlated crash); pass `market` to move one asset.",
                schema(vec![
                    ("account", account),
                    ("sub_account_id", sub),
                    ("market", market("Only move this market's oracle (default: all non-USDC assets).")),
                    ("moves_pct", Json::obj().with("type", Json::str("array")).with("items", Json::obj().with("type", Json::str("number"))).with("description", Json::str("Default [-50,-30,-20,-10,-5,0,5,10,20,30,50]."))),
                ], &["account"]),
            ),
        ])
    }

    pub fn call(&self, name: &str, args: &Json) -> Result<Json> {
        match name {
            "list_markets" => self.list_markets(args),
            "get_account" => self.get_account(args),
            "liquidation_price" => self.liquidation_price(args),
            "simulate" => self.simulate(args),
            "stress_test" => self.stress_test(args),
            _ => Err(Error::new(format!("unknown tool '{name}'"))),
        }
    }

    /// Resolve `account` (+ `sub_account_id`) to one user.
    pub fn resolve(&self, args: &Json) -> Result<Resolved> {
        let account = arg_str(args, "account")?;
        let key = Pubkey::parse(account).map_err(Error::new)?;
        let sub = match arg(args, "sub_account_id") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| Error::new("sub_account_id must be a small non-negative integer"))?,
            ),
        };
        if let Ok(user) = self.source.user(&key) {
            return Ok(Resolved { address: key, user });
        }
        let users = self.source.users_by_authority(&key)?;
        if users.is_empty() {
            return Err(Error::new(format!(
                "{account} is neither a Drift user account nor a wallet with Drift sub-accounts"
            )));
        }
        let want = sub.unwrap_or(0);
        users
            .into_iter()
            .find(|(_, u)| u.sub_account_id == want)
            .map(|(address, user)| Resolved { address, user })
            .ok_or_else(|| Error::new(format!("wallet {account} has no sub-account {want}")))
    }

    fn list_markets(&self, args: &Json) -> Result<Json> {
        let markets = self.source.markets()?;
        let kind = arg(args, "kind").and_then(Json::as_str).unwrap_or("perp");
        let query = arg(args, "query").and_then(Json::as_str).map(|q| q.to_ascii_uppercase());
        let matches = |name: &str| query.as_ref().map_or(true, |q| name.to_ascii_uppercase().contains(q.as_str()));
        let mut out = Json::obj();
        if kind == "perp" || kind == "all" {
            let perps: Vec<Json> = markets.perp.values().filter(|m| matches(&m.name)).map(perp_market_json).collect();
            out.set("perp", Json::Array(perps));
        }
        if kind == "spot" || kind == "all" {
            let spots: Vec<Json> = markets
                .spot
                .values()
                .filter(|m| matches(&m.name))
                .map(|m| {
                    let deposits = dm::get_token_amount(m.deposit_balance, m, BalanceType::Deposit).unwrap_or(0);
                    let borrows = dm::get_token_amount(m.borrow_balance, m, BalanceType::Borrow).unwrap_or(0);
                    Json::obj()
                        .with("market", Json::str(&m.name))
                        .with("market_index", Json::num(m.market_index))
                        .with("oracle_price", price(m.last_oracle_price))
                        .with("total_deposits", rounded(deposits as i128, m.decimals, 2.min(m.decimals)))
                        .with("total_borrows", rounded(borrows as i128, m.decimals, 2.min(m.decimals)))
                        .with("utilization_pct", pct(borrows as i128, deposits as i128))
                        .with("initial_asset_weight", rounded(m.initial_asset_weight as i128, 4, 4))
                        .with("maintenance_asset_weight", rounded(m.maintenance_asset_weight as i128, 4, 4))
                        .with("initial_liability_weight", rounded(m.initial_liability_weight as i128, 4, 4))
                        .with("asset_tier", Json::str(&m.asset_tier))
                        .with("status", Json::str(&m.status))
                })
                .collect();
            out.set("spot", Json::Array(spots));
        }
        if !matches!(kind, "perp" | "spot" | "all") {
            return Err(Error::new("kind must be 'perp', 'spot' or 'all'"));
        }
        out.set("price_source", Json::str("last oracle price cached on each Drift market account"));
        Ok(out)
    }

    fn get_account(&self, args: &Json) -> Result<Json> {
        let r = self.resolve(args)?;
        let markets = self.source.markets()?;
        account_report(&r, &markets, &Prices::default())
    }

    fn liquidation_price(&self, args: &Json) -> Result<Json> {
        let r = self.resolve(args)?;
        let markets = self.source.markets()?;
        let market = markets.find_perp(arg_str(args, "market")?)?;
        let prices = Prices::default();
        let oracle = prices.perp(market);
        let liq = risk::liquidation_price(&r.user, &markets, &prices, market.market_index)?;
        Ok(Json::obj()
            .with("account", Json::str(r.address.to_string()))
            .with("market", Json::str(&market.name))
            .with("oracle_price", price(oracle))
            .with("liquidation_price", liq.map(price).unwrap_or(Json::Null))
            .with("distance_pct", liq.map(|l| pct((l - oracle) as i128, oracle as i128)).unwrap_or(Json::Null))
            .with(
                "note",
                Json::str(match liq {
                    None => "No positive price liquidates this account by moving this oracle alone.",
                    Some(l) if l == oracle => "The account is already at or below maintenance margin.",
                    Some(_) => "Other prices held constant; markets sharing this oracle move together.",
                }),
            ))
    }

    fn simulate(&self, args: &Json) -> Result<Json> {
        let r = self.resolve(args)?;
        let markets = self.source.markets()?;
        let prices = Prices::default();
        let raw = arg(args, "changes")
            .and_then(Json::as_array)
            .ok_or_else(|| Error::new("changes must be a non-empty array"))?;
        if raw.is_empty() {
            return Err(Error::new("changes must be a non-empty array"));
        }
        // Prices first so trades without an explicit price fill at the shocked oracle.
        let mut working = prices.clone();
        let mut changes = Vec::new();
        for c in raw.iter().filter(|c| c.get("type").and_then(Json::as_str) == Some("price")) {
            let change = parse_change(c, &markets, &working)?;
            if let Change::Price { oracle, price } = change {
                working.set(oracle, price);
            }
            changes.push(change);
        }
        for c in raw.iter().filter(|c| c.get("type").and_then(Json::as_str) != Some("price")) {
            changes.push(parse_change(c, &markets, &working)?);
        }
        let (after_user, after_prices) = risk::apply(&r.user, &markets, &prices, &changes)?;
        let before = summary(&r.user, &markets, &prices)?;
        let after = summary(&after_user, &markets, &after_prices)?;
        let after_init =
            risk::margin_calculation(&after_user, &markets, &after_prices, MarginRequirementType::Initial)?;
        let after_maint =
            risk::margin_calculation(&after_user, &markets, &after_prices, MarginRequirementType::Maintenance)?;
        let before_init = risk::margin_calculation(&r.user, &markets, &prices, MarginRequirementType::Initial)?;
        let risk_reducing = after_init.free_collateral() >= before_init.free_collateral();
        let mut positions = Vec::new();
        for p in after_user.perp_positions.iter().filter(|p| p.base_asset_amount != 0) {
            let m = markets.perp(p.market_index)?;
            let liq = risk::liquidation_price(&after_user, &markets, &after_prices, p.market_index)?;
            positions.push(
                Json::obj()
                    .with("market", Json::str(&m.name))
                    .with("size", fixed(p.base_asset_amount as i128, 9))
                    .with("oracle_price", price(after_prices.perp(m)))
                    .with("liquidation_price", liq.map(price).unwrap_or(Json::Null)),
            );
        }
        Ok(Json::obj()
            .with("account", Json::str(r.address.to_string()))
            .with("applied", Json::Array(raw.to_vec()))
            .with("before", before)
            .with("after", after)
            .with("after_positions", Json::Array(positions))
            .with(
                "verdict",
                Json::obj()
                    .with("meets_initial_margin", Json::Bool(after_init.meets_requirement()))
                    .with("risk_reducing", Json::Bool(risk_reducing))
                    .with("would_be_accepted", Json::Bool(after_init.meets_requirement() || risk_reducing))
                    .with("liquidatable", Json::Bool(!after_maint.meets_requirement())),
            )
            .with(
                "note",
                Json::str(
                    "Hypothetical: fills at the given or oracle price, no slippage; fees only if fee_bps is set.",
                ),
            ))
    }

    fn stress_test(&self, args: &Json) -> Result<Json> {
        let r = self.resolve(args)?;
        let markets = self.source.markets()?;
        let base = Prices::default();
        let moves: Vec<i128> = match arg(args, "moves_pct").and_then(Json::as_array) {
            Some(list) => list.iter().map(|m| parse_fixed(m, 2, "moves_pct")).collect::<Result<_>>()?,
            None => vec![-50, -30, -20, -10, -5, 0, 5, 10, 20, 30, 50].into_iter().map(|x| x * 100).collect(),
        };
        if moves.iter().any(|m| *m <= -10_000) {
            return Err(Error::new("moves_pct must be greater than -100"));
        }
        // Which oracles to move.
        let mut oracles: Vec<(Pubkey, i64, String)> = Vec::new();
        if let Some(q) = arg(args, "market").and_then(Json::as_str) {
            let (oracle, p, name) = find_oracle(&markets, &base, q)?;
            oracles.push((oracle, p, name));
        } else {
            for p in r.user.perp_positions.iter().filter(|p| !p.is_available()) {
                let m = markets.perp(p.market_index)?;
                push_unique(&mut oracles, m.oracle, base.perp(m), m.name.clone());
            }
            for s in r.user.spot_positions.iter().filter(|s| !s.is_available() && s.market_index != 0) {
                let m = markets.spot(s.market_index)?;
                push_unique(&mut oracles, m.oracle, base.spot(m), m.name.clone());
            }
        }
        let mut rows = Vec::new();
        for mv in &moves {
            let mut p = base.clone();
            for (oracle, px, _) in &oracles {
                let shocked = (*px as i128 * (10_000 + mv) / 10_000).max(1);
                p.set(*oracle, shocked as i64);
            }
            let maint = risk::margin_calculation(&r.user, &markets, &p, MarginRequirementType::Maintenance)?;
            let init = risk::margin_calculation(&r.user, &markets, &p, MarginRequirementType::Initial)?;
            rows.push(
                Json::obj()
                    .with("move_pct", fixed(*mv, 2))
                    .with("health_pct", Json::num(risk::health(&maint)))
                    .with("total_collateral_usd", usd(maint.total_collateral))
                    .with("maintenance_margin_usd", usd(maint.margin_requirement as i128))
                    .with("free_collateral_usd", usd(init.free_collateral()))
                    .with("liquidatable", Json::Bool(!maint.meets_requirement())),
            );
        }
        Ok(Json::obj()
            .with("account", Json::str(r.address.to_string()))
            .with(
                "moved",
                Json::Array(
                    oracles
                        .iter()
                        .map(|(_, px, n)| Json::obj().with("market", Json::str(n)).with("price", price(*px)))
                        .collect(),
                ),
            )
            .with("rows", Json::Array(rows)))
    }
}

fn push_unique(v: &mut Vec<(Pubkey, i64, String)>, oracle: Pubkey, px: i64, name: String) {
    if !v.iter().any(|(o, _, _)| *o == oracle) {
        v.push((oracle, px, name));
    }
}

/// Resolve a market name to the oracle it reads, trying perps first, then spot.
fn find_oracle(markets: &Markets, prices: &Prices, q: &str) -> Result<(Pubkey, i64, String)> {
    if let Ok(m) = markets.find_perp(q) {
        return Ok((m.oracle, prices.perp(m), m.name.clone()));
    }
    if let Ok(m) = markets.find_spot(q) {
        if m.market_index == 0 {
            return Err(Error::new("USDC is the quote asset; its price is fixed at $1 here"));
        }
        return Ok((m.oracle, prices.spot(m), m.name.clone()));
    }
    Err(Error::new(format!("no perp or spot market matches '{q}'")))
}

fn parse_change(c: &Json, markets: &Markets, prices: &Prices) -> Result<Change> {
    let kind = c.get("type").and_then(Json::as_str).ok_or_else(|| Error::new("each change needs a 'type'"))?;
    let market = c.get("market").and_then(Json::as_str).ok_or_else(|| Error::new("each change needs a 'market'"))?;
    match kind {
        "price" => {
            let (oracle, current, _) = find_oracle(markets, prices, market)?;
            let price = match (arg(c, "price"), arg(c, "change_pct")) {
                (Some(p), None) => parse_fixed(p, 6, "price")?,
                (None, Some(pc)) => current as i128 * (10_000 + parse_fixed(pc, 2, "change_pct")?) / 10_000,
                _ => return Err(Error::new("a price change needs exactly one of 'price' or 'change_pct'")),
            };
            if price <= 0 {
                return Err(Error::new("price must stay positive"));
            }
            Ok(Change::Price { oracle, price: i64::try_from(price).map_err(|_| Error::new("price too large"))? })
        }
        "trade" => {
            let m = markets.find_perp(market)?;
            let size = parse_fixed(arg(c, "size").ok_or_else(|| Error::new("trade needs 'size'"))?, 9, "size")?;
            if size == 0 {
                return Err(Error::new("trade size must be non-zero"));
            }
            let px = match arg(c, "price") {
                Some(p) => parse_fixed(p, 6, "price")?,
                None => prices.perp(m) as i128,
            };
            let notional = size.unsigned_abs() as i128 * px / dm::AMM_RESERVE_PRECISION_I128;
            let fee = match arg(c, "fee_bps") {
                Some(f) => notional * parse_fixed(f, 2, "fee_bps")? / 1_000_000,
                None => 0,
            };
            Ok(Change::Trade {
                market_index: m.market_index,
                base_delta: i64::try_from(size).map_err(|_| Error::new("size too large"))?,
                price: i64::try_from(px).map_err(|_| Error::new("price too large"))?,
                fee: i64::try_from(fee).map_err(|_| Error::new("fee too large"))?,
            })
        }
        "deposit" | "withdraw" => {
            let m = markets.find_spot(market)?;
            let amount = parse_fixed(
                arg(c, "amount").ok_or_else(|| Error::new("deposit/withdraw needs 'amount'"))?,
                m.decimals,
                "amount",
            )?;
            if amount <= 0 {
                return Err(Error::new("amount must be positive"));
            }
            Ok(Change::Transfer {
                market_index: m.market_index,
                token_delta: if kind == "withdraw" { -amount } else { amount },
            })
        }
        other => Err(Error::new(format!("unknown change type '{other}' (price, trade, deposit, withdraw)"))),
    }
}

pub fn perp_market_json(m: &PerpMarket) -> Json {
    let oracle = m.last_oracle_price.max(1) as i128;
    // Funding rates are in FUNDING_RATE_PRECISION (1e9) quote per base per period.
    // hourly % = rate / 1e9 / (price / 1e6) * 100
    let hourly = |rate: i64| rounded(rate as i128 * 100 * 1_000_000 * 10_000_000_000 / (1_000_000_000 * oracle), 10, 6);
    let apr = |rate: i64| rounded(rate as i128 * 100 * 1_000_000 * 24 * 365 * 100 / (1_000_000_000 * oracle), 2, 2);
    Json::obj()
        .with("market", Json::str(&m.name))
        .with("market_index", Json::num(m.market_index))
        .with("oracle_price", price(m.last_oracle_price))
        .with("funding_rate_hourly_pct", hourly(m.last_24h_avg_funding_rate))
        .with("funding_apr_pct", apr(m.last_24h_avg_funding_rate))
        .with("last_funding_rate_hourly_pct", hourly(m.last_funding_rate))
        .with("open_interest_long", rounded(m.base_asset_amount_long, 9, 4))
        .with("open_interest_short", rounded(-m.base_asset_amount_short, 9, 4))
        .with(
            "max_leverage",
            if m.margin_ratio_initial == 0 {
                Json::Null
            } else {
                rounded(10_000 * 100 / m.margin_ratio_initial as i128, 2, 1)
            },
        )
        .with("initial_margin_ratio", rounded(m.margin_ratio_initial as i128, 4, 4))
        .with("maintenance_margin_ratio", rounded(m.margin_ratio_maintenance as i128, 4, 4))
        .with("contract_tier", Json::str(&m.contract_tier))
        .with("contract_type", Json::str(format!("{:?}", m.contract_type)))
        .with("status", Json::str(&m.status))
}

/// Compact risk summary used by `simulate`.
pub fn summary(user: &User, markets: &Markets, prices: &Prices) -> Result<Json> {
    let maint = risk::margin_calculation(user, markets, prices, MarginRequirementType::Maintenance)?;
    let init = risk::margin_calculation(user, markets, prices, MarginRequirementType::Initial)?;
    let (equity, liability) = equity_and_liability(&maint);
    Ok(Json::obj()
        .with("health_pct", Json::num(risk::health(&maint)))
        .with("equity_usd", usd(equity))
        .with("total_collateral_usd", usd(maint.total_collateral))
        .with("maintenance_margin_usd", usd(maint.margin_requirement as i128))
        .with("initial_margin_usd", usd(init.margin_requirement as i128))
        .with("free_collateral_usd", usd(init.free_collateral()))
        .with("leverage", leverage(liability, equity))
        .with("liquidatable", Json::Bool(!maint.meets_requirement())))
}

/// Unweighted net value and gross liabilities (perp notional + spot borrows).
fn equity_and_liability(maint: &MarginCalc) -> (i128, u128) {
    let spot: i128 = maint.spots.iter().map(|s| s.token_value).sum();
    let perp: i128 = maint.perps.iter().map(|p| p.unrealized_pnl + p.unsettled_funding as i128).sum();
    let isolated: i128 = maint.isolated.iter().map(|i| i.deposit_value).sum();
    let liability: u128 = maint.perps.iter().map(|p| p.liability_value).sum::<u128>()
        + maint.spots.iter().filter(|s| s.token_value < 0).map(|s| s.token_value.unsigned_abs()).sum::<u128>();
    (spot + perp + isolated, liability)
}

fn leverage(liability: u128, equity: i128) -> Json {
    if equity <= 0 {
        return if liability == 0 { Json::num(0) } else { Json::Null };
    }
    rounded(liability as i128 * 10_000 / equity, 4, 2)
}

pub fn account_report(r: &Resolved, markets: &Markets, prices: &Prices) -> Result<Json> {
    let user = &r.user;
    let maint = risk::margin_calculation(user, markets, prices, MarginRequirementType::Maintenance)?;
    let mut warnings: Vec<Json> = Vec::new();
    let now = now_ts();

    let mut perps = Vec::new();
    for (line, pos) in maint.perps.iter().zip(user.perp_positions.iter().filter(|p| !p.is_available())) {
        let m = markets.perp(pos.market_index)?;
        let base = pos.base_asset_amount as i128;
        let entry = |quote: i64| {
            if base == 0 {
                Json::Null
            } else {
                price((quote as i128 * dm::BASE_PRECISION as i128 / base).unsigned_abs() as i64)
            }
        };
        let liq = if base != 0 { risk::liquidation_price(user, markets, prices, pos.market_index)? } else { None };
        let mut j = Json::obj()
            .with("market", Json::str(&m.name))
            .with(
                "side",
                Json::str(if base > 0 {
                    "long"
                } else if base < 0 {
                    "short"
                } else {
                    "flat"
                }),
            )
            .with("size", fixed(base, 9))
            .with("entry_price", entry(pos.quote_entry_amount))
            .with("break_even_price", entry(pos.quote_break_even_amount))
            .with("oracle_price", price(line.oracle_price))
            .with("notional_usd", usd(line.base_asset_value as i128))
            .with("unrealized_pnl_usd", usd(line.unrealized_pnl))
            .with("unsettled_funding_usd", usd(line.unsettled_funding as i128))
            .with("maintenance_margin_usd", usd(line.margin_requirement as i128))
            .with("margin_ratio", rounded(line.margin_ratio as i128, 4, 4))
            .with("liquidation_price", liq.map(price).unwrap_or(Json::Null))
            .with(
                "distance_to_liquidation_pct",
                liq.map(|l| pct((l - line.oracle_price) as i128, line.oracle_price as i128)).unwrap_or(Json::Null),
            )
            .with("isolated", Json::Bool(pos.is_isolated()));
        if pos.is_isolated() {
            if let Some(iso) = maint.isolated.iter().find(|i| i.market_index == pos.market_index) {
                j.set("isolated_collateral_usd", usd(iso.deposit_value));
            }
        }
        if pos.open_orders > 0 {
            j.set("open_orders", Json::num(pos.open_orders));
        }
        if pos.lp_shares > 0 {
            warnings.push(Json::str(format!("{}: position holds legacy LP shares, which are not modelled", m.name)));
        }
        if now > 0 && m.last_oracle_price_ts > 0 && now - m.last_oracle_price_ts > 3600 {
            warnings.push(Json::str(format!(
                "{}: cached oracle price is {} old",
                m.name,
                age(now - m.last_oracle_price_ts)
            )));
        }
        perps.push(j);
    }

    let mut spots = Vec::new();
    for line in &maint.spots {
        let m = markets.spot(line.market_index)?;
        spots.push(
            Json::obj()
                .with("market", Json::str(&m.name))
                .with("kind", Json::str(if line.token_amount < 0 { "borrow" } else { "deposit" }))
                .with("balance", fixed(line.token_amount, m.decimals))
                .with("oracle_price", price(line.oracle_price))
                .with("value_usd", usd(line.token_value))
                .with("maintenance_weight", rounded(line.weight as i128, 4, 4)),
        );
    }

    if user.margin_mode != crate::drift::accounts::MarginMode::Default {
        warnings.push(Json::str(format!("account uses {:?} margin mode", user.margin_mode)));
    }
    warnings.push(Json::str(
        "initial-margin figures omit Drift's pnl-pool imbalance haircut on positive unrealized pnl; maintenance figures (liquidation) are exact",
    ));

    Ok(Json::obj()
        .with("account", Json::str(r.address.to_string()))
        .with("authority", Json::str(user.authority.to_string()))
        .with("sub_account_id", Json::num(user.sub_account_id))
        .with("name", Json::str(&user.name))
        .with("status", Json::Array(user.status_flags().into_iter().map(Json::str).collect()))
        .with("summary", summary(user, markets, prices)?)
        .with("perp_positions", Json::Array(perps))
        .with("spot_balances", Json::Array(spots))
        .with("price_source", Json::str("last oracle price cached on each Drift market account"))
        .with("warnings", Json::Array(warnings)))
}

fn age(secs: i64) -> String {
    match secs {
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_rendering() {
        assert_eq!(fixed(1_500_000, 6).to_string(), "1.5");
        assert_eq!(fixed(-1, 6).to_string(), "-0.000001");
        assert_eq!(fixed(0, 9).to_string(), "0");
        assert_eq!(rounded(1_234_567, 6, 2).to_string(), "1.23");
        assert_eq!(rounded(-1_235_000, 6, 2).to_string(), "-1.24");
        assert_eq!(pct(-25, 100).to_string(), "-25");
        assert_eq!(pct(1, 3).to_string(), "33.33");
    }

    #[test]
    fn parses_decimals_exactly() {
        assert_eq!(parse_fixed(&Json::Number("120.5".into()), 6, "p").unwrap(), 120_500_000);
        assert_eq!(parse_fixed(&Json::str("-0.000000001"), 9, "s").unwrap(), -1);
        assert_eq!(parse_fixed(&Json::str(".5"), 2, "x").unwrap(), 50);
        assert!(parse_fixed(&Json::Number("1e3".into()), 6, "p").is_err());
        assert!(parse_fixed(&Json::str("0.0000001"), 6, "p").is_err());
        assert!(parse_fixed(&Json::str("abc"), 6, "p").is_err());
        assert!(parse_fixed(&Json::str("-"), 6, "p").is_err());
        assert!(parse_fixed(&Json::Bool(true), 6, "p").is_err());
    }
}
