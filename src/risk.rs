//! Account-level risk on top of the Drift math port: margin calculation
//! (cross + isolated, initial + maintenance), health, liquidation prices and
//! what-if simulation.
//!
//! Prices are keyed by oracle account, not by market: SOL-PERP and the SOL spot
//! market read the same oracle, so shocking "SOL" moves collateral and
//! positions together, as it would on-chain.

use std::collections::BTreeMap;

use crate::codec::Pubkey;
use crate::drift::accounts::{BalanceType, PerpMarket, PerpPosition, SpotMarket, SpotPosition, User};
use crate::drift::math::{self as dm, MarginRequirementType};
use crate::{Error, Result};

#[derive(Clone, Debug, Default)]
pub struct Markets {
    pub perp: BTreeMap<u16, PerpMarket>,
    pub spot: BTreeMap<u16, SpotMarket>,
}

impl Markets {
    pub fn perp(&self, index: u16) -> Result<&PerpMarket> {
        self.perp.get(&index).ok_or_else(|| Error::new(format!("perp market {index} not loaded")))
    }

    pub fn spot(&self, index: u16) -> Result<&SpotMarket> {
        self.spot.get(&index).ok_or_else(|| Error::new(format!("spot market {index} not loaded")))
    }

    /// Resolve "SOL-PERP", "sol", "SOL" or "1" to a perp market.
    pub fn find_perp(&self, query: &str) -> Result<&PerpMarket> {
        let q = query.trim().to_ascii_uppercase();
        if let Ok(i) = q.parse::<u16>() {
            return self.perp(i);
        }
        let want = if q.ends_with("-PERP") || q.ends_with("-BET") { q.clone() } else { format!("{q}-PERP") };
        self.perp
            .values()
            .find(|m| m.name.to_ascii_uppercase() == want || m.name.to_ascii_uppercase() == q)
            .ok_or_else(|| Error::new(format!("no perp market matches '{query}'")))
    }

    pub fn find_spot(&self, query: &str) -> Result<&SpotMarket> {
        let q = query.trim().to_ascii_uppercase();
        if let Ok(i) = q.parse::<u16>() {
            return self.spot(i);
        }
        self.spot
            .values()
            .find(|m| m.name.to_ascii_uppercase() == q)
            .ok_or_else(|| Error::new(format!("no spot market matches '{query}'")))
    }
}

/// Oracle prices (PRICE_PRECISION). Defaults to the last price each market cached.
#[derive(Clone, Debug, Default)]
pub struct Prices {
    overrides: BTreeMap<Pubkey, i64>,
}

impl Prices {
    pub fn set(&mut self, oracle: Pubkey, price: i64) {
        self.overrides.insert(oracle, price);
    }

    pub fn perp(&self, m: &PerpMarket) -> i64 {
        *self.overrides.get(&m.oracle).unwrap_or(&m.last_oracle_price)
    }

    pub fn spot(&self, m: &SpotMarket) -> i64 {
        *self.overrides.get(&m.oracle).unwrap_or(&m.last_oracle_price)
    }

    pub fn is_overridden(&self, oracle: &Pubkey) -> bool {
        self.overrides.contains_key(oracle)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PerpLine {
    pub market_index: u16,
    pub isolated: bool,
    pub oracle_price: i64,
    pub base_asset_amount: i64,
    pub base_asset_value: u128,
    pub unrealized_pnl: i128,
    pub unsettled_funding: i64,
    /// Weighted pnl that counts toward collateral.
    pub weighted_pnl: i128,
    pub worst_case_base: i128,
    pub liability_value: u128,
    pub margin_ratio: u32,
    pub margin_requirement: u128,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpotLine {
    pub market_index: u16,
    pub oracle_price: i64,
    pub token_amount: i128,
    pub token_value: i128,
    pub weight: u32,
    /// Weighted contribution to collateral (deposits).
    pub collateral: i128,
    /// Weighted contribution to the requirement (borrows, open orders).
    pub margin_requirement: u128,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IsolatedCalc {
    pub market_index: u16,
    /// Quote deposited into the isolated position (unweighted).
    pub deposit_value: i128,
    /// Deposit plus weighted pnl.
    pub collateral: i128,
    pub margin_requirement: u128,
}

impl IsolatedCalc {
    pub fn free_collateral(&self) -> i128 {
        self.collateral - self.margin_requirement as i128
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MarginCalc {
    pub margin_type: MarginRequirementType,
    /// Cross-margin collateral and requirement (QUOTE_PRECISION).
    pub total_collateral: i128,
    pub margin_requirement: u128,
    pub isolated: Vec<IsolatedCalc>,
    pub perps: Vec<PerpLine>,
    pub spots: Vec<SpotLine>,
}

impl MarginCalc {
    pub fn free_collateral(&self) -> i128 {
        self.total_collateral - self.margin_requirement as i128
    }

    /// Cross account and every isolated position meet the requirement.
    pub fn meets_requirement(&self) -> bool {
        self.total_collateral >= self.margin_requirement as i128
            && self.isolated.iter().all(|i| i.free_collateral() >= 0)
    }
}

/// `calculate_margin_requirement_and_total_collateral_and_liability_info`, for the
/// non-strict case (no TWAP clamping) with a $1 quote asset.
pub fn margin_calculation(
    user: &User,
    markets: &Markets,
    prices: &Prices,
    margin_type: MarginRequirementType,
) -> Result<MarginCalc> {
    let mut calc = MarginCalc {
        margin_type,
        total_collateral: 0,
        margin_requirement: 0,
        isolated: Vec::new(),
        perps: Vec::new(),
        spots: Vec::new(),
    };
    let user_custom = if margin_type == MarginRequirementType::Initial { user.max_margin_ratio } else { 0 };

    for pos in user.spot_positions.iter().filter(|p| !p.is_available()) {
        let line = spot_line(pos, markets.spot(pos.market_index)?, prices, margin_type, user_custom)?;
        calc.total_collateral += line.collateral;
        calc.margin_requirement += line.margin_requirement;
        calc.spots.push(line);
    }

    let high_leverage = |t: MarginRequirementType| {
        use crate::drift::accounts::MarginMode::*;
        user.margin_mode == HighLeverage
            || (t == MarginRequirementType::Maintenance && user.margin_mode == HighLeverageMaintenance)
    };

    for pos in user.perp_positions.iter().filter(|p| !p.is_available()) {
        let market = markets.perp(pos.market_index)?;
        let custom = if margin_type == MarginRequirementType::Initial {
            user_custom.max(pos.max_margin_ratio as u32)
        } else {
            0
        };
        let line = perp_line(pos, market, prices.perp(market), margin_type, custom, high_leverage(margin_type))?;
        if pos.is_isolated() {
            let quote = markets.spot(market.quote_spot_market_index)?;
            let amount =
                dm::get_token_amount(pos.isolated_position_scaled_balance as u128, quote, BalanceType::Deposit)?;
            let value = dm::get_token_value(amount as i128, quote.decimals, prices.spot(quote))?;
            calc.isolated.push(IsolatedCalc {
                market_index: market.market_index,
                deposit_value: value,
                collateral: value + line.weighted_pnl,
                margin_requirement: line.margin_requirement,
            });
        } else {
            calc.total_collateral += line.weighted_pnl;
            calc.margin_requirement += line.margin_requirement;
        }
        calc.perps.push(line);
    }
    Ok(calc)
}

fn spot_line(
    pos: &SpotPosition,
    market: &SpotMarket,
    prices: &Prices,
    t: MarginRequirementType,
    user_custom: u32,
) -> Result<SpotLine> {
    let price = prices.spot(market);
    let amount = dm::signed_token_amount(pos.scaled_balance as u128, market, pos.balance_type)?;
    let value = dm::get_token_value(amount, market.decimals, price)?;

    if market.market_index == 0 {
        // The quote asset counts at face value; its open orders are ignored, as on-chain.
        return Ok(SpotLine {
            market_index: 0,
            oracle_price: price,
            token_amount: amount,
            token_value: value,
            weight: dm::SPOT_WEIGHT_PRECISION,
            collateral: value.max(0),
            margin_requirement: if value < 0 { value.unsigned_abs() } else { 0 },
        });
    }

    // `get_worst_case_fill_simulation`: assume every open order on one side fills
    // and keep whichever side leaves less free collateral.
    struct Sim {
        amount: i128,
        value: i128,
        weighted: i128,
        weight: u32,
        orders_value: i128,
    }
    let simulate = |open: i128| -> Result<Sim> {
        let orders_value = if open == 0 { 0 } else { dm::get_token_value(-open, market.decimals, price)? };
        let amount = amount + open;
        let value = value - orders_value;
        let (weighted, weight) = weigh(market, amount, value, price, t, user_custom)?;
        Ok(Sim { amount, value, weighted, weight, orders_value })
    };
    let sim = if pos.open_bids == 0 && pos.open_asks == 0 {
        simulate(0)?
    } else {
        let bid = simulate(pos.open_bids as i128)?;
        let ask = simulate(pos.open_asks as i128)?;
        if ask.weighted + ask.orders_value <= bid.weighted + bid.orders_value {
            ask
        } else {
            bid
        }
    };

    let mut collateral = 0i128;
    let mut requirement = pos.open_orders as u128 * dm::OPEN_ORDER_MARGIN_REQUIREMENT;
    if sim.value > 0 {
        collateral += sim.weighted;
    } else if sim.value < 0 {
        requirement += sim.weighted.unsigned_abs();
    }
    if sim.orders_value > 0 {
        collateral += sim.orders_value;
    } else {
        requirement += sim.orders_value.unsigned_abs();
    }
    Ok(SpotLine {
        market_index: market.market_index,
        oracle_price: price,
        token_amount: sim.amount,
        token_value: sim.value,
        weight: sim.weight,
        collateral,
        margin_requirement: requirement,
    })
}

/// Asset or liability weighting of a spot balance, with the user's custom margin ratio.
fn weigh(
    market: &SpotMarket,
    amount: i128,
    value: i128,
    price: i64,
    t: MarginRequirementType,
    user_custom: u32,
) -> Result<(i128, u32)> {
    if market.market_index == 0 {
        return Ok((value, dm::SPOT_WEIGHT_PRECISION));
    }
    if value > 0 {
        let mut w = dm::spot_asset_weight(market, amount.unsigned_abs(), price, t)?;
        if user_custom > 0 {
            w = w.min(dm::SPOT_WEIGHT_PRECISION.saturating_sub(user_custom));
        }
        Ok((value * w as i128 / dm::SPOT_WEIGHT_PRECISION as i128, w))
    } else if value < 0 {
        let mut w = dm::spot_liability_weight(market, amount.unsigned_abs(), t)?;
        if user_custom > 0 {
            w = w.max(dm::SPOT_WEIGHT_PRECISION + user_custom);
        }
        Ok((value * w as i128 / dm::SPOT_WEIGHT_PRECISION as i128, w))
    } else {
        Ok((0, 0))
    }
}

/// `calculate_perp_position_value_and_pnl` with a $1 quote price.
pub fn perp_line(
    pos: &PerpPosition,
    market: &PerpMarket,
    oracle_price: i64,
    t: MarginRequirementType,
    custom_margin_ratio: u32,
    high_leverage: bool,
) -> Result<PerpLine> {
    let valuation_price = if market.is_settlement() { market.expiry_price } else { oracle_price };
    let funding = dm::unsettled_funding(market, pos)?;
    let (base_value, pnl) = dm::base_asset_value_and_pnl(pos, valuation_price);
    let total_pnl = pnl + funding as i128;
    let (worst_base, liability) = dm::worst_case_liability_value(pos, oracle_price, market.contract_type);
    let (ratio, mut requirement) = if market.is_settlement() {
        (0, 0)
    } else {
        let ratio =
            custom_margin_ratio.max(dm::perp_margin_ratio(market, worst_base.unsigned_abs(), t, high_leverage)?);
        (ratio, liability * ratio as u128 / dm::MARGIN_PRECISION_U128)
    };
    requirement += pos.open_orders as u128 * dm::OPEN_ORDER_MARGIN_REQUIREMENT;
    let weight = dm::unrealized_asset_weight(market, total_pnl, t)?;
    let mut weighted = total_pnl;
    if weight != dm::SPOT_WEIGHT_PRECISION {
        weighted = weighted * weight as i128 / dm::SPOT_WEIGHT_PRECISION as i128;
    }
    if t == MarginRequirementType::Initial {
        weighted = weighted.min(dm::MAX_POSITIVE_UPNL_FOR_INITIAL_MARGIN);
    }
    Ok(PerpLine {
        market_index: market.market_index,
        isolated: pos.is_isolated(),
        oracle_price,
        base_asset_amount: pos.base_asset_amount,
        base_asset_value: base_value,
        unrealized_pnl: pnl,
        unsettled_funding: funding,
        weighted_pnl: weighted,
        worst_case_base: worst_base,
        liability_value: liability,
        margin_ratio: ratio,
        margin_requirement: requirement,
    })
}

/// Health 0..=100 the way Drift's UI reports it: 100 * (1 - maintenance requirement / collateral).
pub fn health(maint: &MarginCalc) -> u8 {
    let collateral = maint.total_collateral + maint.isolated.iter().map(|i| i.collateral).sum::<i128>();
    let requirement = maint.margin_requirement + maint.isolated.iter().map(|i| i.margin_requirement).sum::<u128>();
    if collateral < 0 {
        return 0;
    }
    if requirement == 0 {
        return 100;
    }
    if collateral == 0 || requirement as i128 >= collateral {
        return 0;
    }
    (100 - requirement * 100 / collateral as u128).min(100) as u8
}

/// Oracle price at which the account (or the isolated position) hits maintenance margin,
/// moving only `oracle` and everything priced off it. `None`: no such price in range.
pub fn liquidation_price(user: &User, markets: &Markets, prices: &Prices, market_index: u16) -> Result<Option<i64>> {
    let market = markets.perp(market_index)?;
    let pos = user
        .perp_positions
        .iter()
        .find(|p| p.market_index == market_index && !p.is_available())
        .ok_or_else(|| Error::new(format!("no open position in perp market {market_index}")))?;
    if pos.base_asset_amount == 0 {
        return Ok(None);
    }
    let isolated = pos.is_isolated();
    let oracle = market.oracle;
    let free_at = |price: i64| -> Result<i128> {
        let mut p = prices.clone();
        p.set(oracle, price);
        let c = margin_calculation(user, markets, &p, MarginRequirementType::Maintenance)?;
        Ok(if isolated {
            c.isolated.iter().find(|i| i.market_index == market_index).map(|i| i.free_collateral()).unwrap_or(0)
        } else {
            c.free_collateral()
        })
    };
    let now = prices.perp(market);
    if now <= 0 {
        return Ok(None);
    }
    if free_at(now)? < 0 {
        return Ok(Some(now)); // already below maintenance
    }
    // Losses grow toward lower prices for net longs and higher prices for net shorts.
    let long = pos.base_asset_amount > 0;
    let (mut safe, mut bad) = if long {
        if free_at(1)? >= 0 {
            return Ok(None);
        }
        (now, 1)
    } else {
        let cap = now.saturating_mul(100);
        if free_at(cap)? >= 0 {
            return Ok(None);
        }
        (now, cap)
    };
    // Bisection to one price tick (1e-6).
    while (safe - bad).abs() > 1 {
        let mid = safe + (bad - safe) / 2;
        if free_at(mid)? >= 0 {
            safe = mid;
        } else {
            bad = mid;
        }
    }
    Ok(Some(safe))
}

/// A hypothetical change for `simulate`.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Set the oracle price of a market (and everything sharing its oracle).
    Price { oracle: Pubkey, price: i64 },
    /// Trade `base_delta` (BASE_PRECISION, signed) of a perp at `price`, paying `fee` (QUOTE_PRECISION).
    Trade { market_index: u16, base_delta: i64, price: i64, fee: i64 },
    /// Deposit (positive) or withdraw (negative) tokens (token precision) of a spot market.
    Transfer { market_index: u16, token_delta: i128 },
}

/// Apply changes to copies of the user and prices.
pub fn apply(user: &User, markets: &Markets, prices: &Prices, changes: &[Change]) -> Result<(User, Prices)> {
    let mut user = user.clone();
    let mut prices = prices.clone();
    for change in changes {
        match *change {
            Change::Price { oracle, price } => {
                if price <= 0 {
                    return Err(Error::new("price must be positive"));
                }
                prices.set(oracle, price)
            }
            Change::Trade { market_index, base_delta, price, fee } => {
                let market = markets.perp(market_index)?;
                let slot = match user
                    .perp_positions
                    .iter()
                    .position(|p| p.market_index == market_index && !p.is_available())
                {
                    Some(i) => i,
                    None => {
                        let free = user
                            .perp_positions
                            .iter()
                            .position(|p| p.is_available())
                            .ok_or_else(|| Error::new("all 8 perp position slots are in use"))?;
                        user.perp_positions[free] = PerpPosition::empty(market_index);
                        free
                    }
                };
                let pos = &mut user.perp_positions[slot];
                let notional = base_delta as i128 * price as i128 / dm::AMM_RESERVE_PRECISION_I128;
                if pos.base_asset_amount == 0 {
                    pos.last_cumulative_funding_rate = i64::try_from(if base_delta > 0 {
                        market.cumulative_funding_rate_long
                    } else {
                        market.cumulative_funding_rate_short
                    })
                    .unwrap_or(0);
                }
                let quote_delta = i64::try_from(-notional - fee as i128).map_err(|_| Error::new("trade too large"))?;
                let old_base = pos.base_asset_amount;
                let new_base = old_base.checked_add(base_delta).ok_or_else(|| Error::new("trade too large"))?;
                pos.quote_asset_amount += quote_delta;
                if old_base == 0 || old_base.signum() == base_delta.signum() {
                    // opening or increasing: entry accumulates
                    pos.quote_entry_amount += quote_delta;
                    pos.quote_break_even_amount += quote_delta;
                } else if new_base == 0 || new_base.signum() == old_base.signum() {
                    // reducing or closing: the rest keeps its entry price
                    let keep =
                        |q: i64| (q as i128 * new_base.unsigned_abs() as i128 / old_base.unsigned_abs() as i128) as i64;
                    pos.quote_entry_amount = keep(pos.quote_entry_amount);
                    pos.quote_break_even_amount = keep(pos.quote_break_even_amount);
                } else {
                    // flipping: the new side is entered at this trade's price
                    let entry = -(new_base as i128 * price as i128 / dm::AMM_RESERVE_PRECISION_I128) as i64;
                    pos.quote_entry_amount = entry;
                    pos.quote_break_even_amount = entry;
                }
                pos.base_asset_amount = new_base;
            }
            Change::Transfer { market_index, token_delta } => {
                let market = markets.spot(market_index)?;
                let slot = match user
                    .spot_positions
                    .iter()
                    .position(|p| p.market_index == market_index && !p.is_available())
                {
                    Some(i) => i,
                    None => {
                        let free = user
                            .spot_positions
                            .iter()
                            .position(|p| p.is_available())
                            .ok_or_else(|| Error::new("all 8 spot position slots are in use"))?;
                        user.spot_positions[free] = SpotPosition {
                            market_index,
                            scaled_balance: 0,
                            balance_type: BalanceType::Deposit,
                            open_bids: 0,
                            open_asks: 0,
                            open_orders: 0,
                        };
                        free
                    }
                };
                let pos = &mut user.spot_positions[slot];
                let current = dm::signed_token_amount(pos.scaled_balance as u128, market, pos.balance_type)?;
                let next = current + token_delta;
                let (balance_type, interest) = if next < 0 {
                    (BalanceType::Borrow, market.cumulative_borrow_interest)
                } else {
                    (BalanceType::Deposit, market.cumulative_deposit_interest)
                };
                // inverse of get_token_amount
                let precision_increase = 10u128.pow(19 - market.decimals);
                let scaled = next.unsigned_abs() * precision_increase / interest.max(1);
                pos.balance_type = balance_type;
                pos.scaled_balance = u64::try_from(scaled).map_err(|_| Error::new("transfer too large"))?;
            }
        }
    }
    Ok((user, prices))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drift::accounts::MarginMode;
    use crate::drift::math::tests::{perp_market, spot_market};
    use crate::drift::math::{BASE_PRECISION, PRICE_PRECISION_I64, QUOTE_PRECISION};

    fn usdc() -> SpotMarket {
        let mut m = spot_market();
        m.name = "USDC".into();
        m.initial_asset_weight = 10000;
        m.maintenance_asset_weight = 10000;
        m.initial_liability_weight = 10000;
        m.maintenance_liability_weight = 10000;
        m.oracle = Pubkey([1; 32]);
        m
    }

    fn sol_spot() -> SpotMarket {
        let mut m = spot_market();
        m.name = "SOL".into();
        m.market_index = 1;
        m.decimals = 9;
        m.oracle = Pubkey([2; 32]);
        m.last_oracle_price = 100 * PRICE_PRECISION_I64;
        m.initial_asset_weight = 8000;
        m.maintenance_asset_weight = 9000;
        m.initial_liability_weight = 12000;
        m.maintenance_liability_weight = 11000;
        m
    }

    fn sol_perp() -> PerpMarket {
        let mut m = perp_market();
        m.name = "SOL-PERP".into();
        m.oracle = Pubkey([2; 32]);
        m.last_oracle_price = 100 * PRICE_PRECISION_I64;
        m.margin_ratio_initial = 2000;
        m.margin_ratio_maintenance = 500;
        m.unrealized_pnl_initial_asset_weight = 10000;
        m.unrealized_pnl_maintenance_asset_weight = 10000;
        m
    }

    fn markets() -> Markets {
        let mut m = Markets::default();
        m.spot.insert(0, usdc());
        m.spot.insert(1, sol_spot());
        m.perp.insert(0, sol_perp());
        m
    }

    fn empty_user() -> User {
        User {
            authority: Pubkey::default(),
            delegate: Pubkey::default(),
            name: "t".into(),
            sub_account_id: 0,
            status: 0,
            max_margin_ratio: 0,
            margin_mode: MarginMode::Default,
            pool_id: 0,
            spot_positions: (0..8)
                .map(|_| SpotPosition {
                    market_index: 0,
                    scaled_balance: 0,
                    balance_type: BalanceType::Deposit,
                    open_bids: 0,
                    open_asks: 0,
                    open_orders: 0,
                })
                .collect(),
            perp_positions: (0..8).map(|_| PerpPosition::empty(0)).collect(),
        }
    }

    fn usdc_amount(dollars: i128) -> i128 {
        dollars * QUOTE_PRECISION as i128
    }

    fn spot_pos(market_index: u16, scaled_balance: u64, open_bids: i64, open_asks: i64) -> SpotPosition {
        SpotPosition {
            market_index,
            scaled_balance,
            balance_type: BalanceType::Deposit,
            open_bids,
            open_asks,
            open_orders: (open_bids != 0 || open_asks != 0) as u8,
        }
    }

    /// protocol-v2 math/margin/tests.rs: usdc_deposit_and_5x_sol_bid / _ask and
    /// sol_deposit_and_5x_sol_ask (initial margin, open spot orders).
    #[test]
    fn drift_golden_spot_open_order_scenarios() {
        let ms = markets();
        let sol = 1_000_000_000i64; // 1e9
        let bal = 1_000_000_000u64; // SPOT_BALANCE_PRECISION
        let cases = [
            (spot_pos(0, 10_000 * bal, 0, 0), spot_pos(1, 0, 500 * sol, 0), 50000010000u128, 50000000000i128),
            (spot_pos(0, 10_000 * bal, 0, 0), spot_pos(1, 0, 0, -500 * sol), 60000010000, 60000000000),
            (spot_pos(0, 0, 0, 0), spot_pos(1, 500 * bal, 0, -3000 * sol), 300000010000, 300000000000),
        ];
        for (usdc, sol_pos, want_req, want_coll) in cases {
            let mut user = empty_user();
            user.spot_positions[0] = usdc;
            user.spot_positions[1] = sol_pos;
            let c = margin_calculation(&user, &ms, &Prices::default(), MarginRequirementType::Initial).unwrap();
            assert_eq!((c.margin_requirement, c.total_collateral), (want_req, want_coll));
        }
    }

    /// protocol-v2 math/margin/tests.rs::calculate_user_equity_value_tests (BTC short).
    #[test]
    fn drift_golden_perp_requirement_and_upnl() {
        let mut m = perp_market();
        m.margin_ratio_initial = 1000;
        m.margin_ratio_maintenance = 500;
        m.imf_factor = 1000;
        m.unrealized_pnl_imf_factor = 1000;
        m.unrealized_pnl_initial_asset_weight = 10000;
        m.unrealized_pnl_maintenance_asset_weight = 10000;
        let pos = PerpPosition {
            base_asset_amount: -(12295081967 / 2_i64),
            quote_asset_amount: 153688524588,
            ..PerpPosition::empty(0)
        };
        let t = MarginRequirementType::Initial;
        let a = perp_line(&pos, &m, 22050 * PRICE_PRECISION_I64, t, 0, false).unwrap();
        assert_eq!((a.margin_requirement, a.weighted_pnl), (13555327867, 100000000));
        let b = perp_line(&pos, &m, 21050 * PRICE_PRECISION_I64, t, 0, false).unwrap();
        assert_eq!((b.margin_requirement, b.weighted_pnl), (12940573769, 100000000));
        assert_eq!(b.unrealized_pnl, 24282786896);
        for (mult, w) in [(1, 9516), (10, 7368), (100, 4299), (1000, 1855), (10000, 663), (800000, 78)] {
            assert_eq!(dm::unrealized_asset_weight(&m, 24282786896 * mult, t).unwrap(), w);
        }
    }

    #[test]
    fn deposit_trade_and_health() {
        let ms = markets();
        let (user, prices) = apply(
            &empty_user(),
            &ms,
            &Prices::default(),
            &[
                Change::Transfer { market_index: 0, token_delta: usdc_amount(1_000) },
                // 20 SOL long at $100 = $2,000 notional (2x)
                Change::Trade {
                    market_index: 0,
                    base_delta: 20 * BASE_PRECISION as i64,
                    price: 100 * PRICE_PRECISION_I64,
                    fee: 0,
                },
            ],
        )
        .unwrap();
        let maint = margin_calculation(&user, &ms, &prices, MarginRequirementType::Maintenance).unwrap();
        assert_eq!(maint.total_collateral, usdc_amount(1_000));
        assert_eq!(maint.margin_requirement, usdc_amount(100) as u128); // 5% of $2,000
        assert_eq!(health(&maint), 90);
        let init = margin_calculation(&user, &ms, &prices, MarginRequirementType::Initial).unwrap();
        assert_eq!(init.free_collateral(), usdc_amount(600)); // 1000 - 20% of 2000

        // Liquidation when 1000 + 20*(p-100) = 0.05*20*p  →  p = 1000/19 ≈ 52.6316
        let liq = liquidation_price(&user, &ms, &prices, 0).unwrap().unwrap();
        assert!((liq - 52_631_578).abs() <= 2, "liq={liq}");
    }

    #[test]
    fn short_liquidates_above() {
        let ms = markets();
        let (user, prices) = apply(
            &empty_user(),
            &ms,
            &Prices::default(),
            &[
                Change::Transfer { market_index: 0, token_delta: usdc_amount(1_000) },
                Change::Trade {
                    market_index: 0,
                    base_delta: -20 * BASE_PRECISION as i64,
                    price: 100 * PRICE_PRECISION_I64,
                    fee: 0,
                },
            ],
        )
        .unwrap();
        // 1000 - 20*(p-100) = 0.05*20*p  →  p = 3000/21 ≈ 142.857
        let liq = liquidation_price(&user, &ms, &prices, 0).unwrap().unwrap();
        assert!((liq - 142_857_142).abs() <= 2, "liq={liq}");
    }

    #[test]
    fn sol_collateral_moves_with_sol_perp() {
        let ms = markets();
        // 10 SOL deposited, long 10 SOL-PERP: both lose as SOL falls
        let (user, prices) = apply(
            &empty_user(),
            &ms,
            &Prices::default(),
            &[
                Change::Transfer { market_index: 1, token_delta: 10 * BASE_PRECISION as i128 },
                Change::Trade {
                    market_index: 0,
                    base_delta: 10 * BASE_PRECISION as i64,
                    price: 100 * PRICE_PRECISION_I64,
                    fee: 0,
                },
            ],
        )
        .unwrap();
        // collateral 0.9*10p + 10(p-100) = 0.05*10p  →  p = 1000/18.5 ≈ 54.05
        let liq = liquidation_price(&user, &ms, &prices, 0).unwrap().unwrap();
        assert!((liq - 54_054_054).abs() <= 2, "liq={liq}");
    }

    #[test]
    fn fully_collateralised_long_never_liquidates() {
        let ms = markets();
        let (user, prices) = apply(
            &empty_user(),
            &ms,
            &Prices::default(),
            &[
                Change::Transfer { market_index: 0, token_delta: usdc_amount(10_000) },
                Change::Trade {
                    market_index: 0,
                    base_delta: BASE_PRECISION as i64,
                    price: 100 * PRICE_PRECISION_I64,
                    fee: 0,
                },
            ],
        )
        .unwrap();
        assert_eq!(liquidation_price(&user, &ms, &prices, 0).unwrap(), None);
    }

    #[test]
    fn trade_entry_bookkeeping() {
        let ms = markets();
        let px = |d: i64| d * PRICE_PRECISION_I64;
        let b = BASE_PRECISION as i64;
        let q = QUOTE_PRECISION as i64;
        let run = |changes: &[Change]| {
            apply(&empty_user(), &ms, &Prices::default(), changes).unwrap().0.perp_positions[0].clone()
        };
        let open = Change::Trade { market_index: 0, base_delta: 10 * b, price: px(100), fee: 0 };
        // add 10 more at 120: entry 110
        let p = run(&[open.clone(), Change::Trade { market_index: 0, base_delta: 10 * b, price: px(120), fee: 0 }]);
        assert_eq!(p.quote_entry_amount, -2_200 * q);
        // sell half at 150: the rest keeps entry 100, realised pnl sits in quote
        let p = run(&[open.clone(), Change::Trade { market_index: 0, base_delta: -5 * b, price: px(150), fee: 0 }]);
        assert_eq!((p.base_asset_amount, p.quote_entry_amount, p.quote_asset_amount), (5 * b, -500 * q, -250 * q));
        // flip to short 5 at 90: entry 90
        let p = run(&[open, Change::Trade { market_index: 0, base_delta: -15 * b, price: px(90), fee: 0 }]);
        assert_eq!((p.base_asset_amount, p.quote_entry_amount), (-5 * b, 450 * q));
    }

    #[test]
    fn withdraw_past_zero_becomes_borrow() {
        let ms = markets();
        let (user, prices) = apply(
            &empty_user(),
            &ms,
            &Prices::default(),
            &[
                Change::Transfer { market_index: 1, token_delta: 10 * BASE_PRECISION as i128 },
                Change::Transfer { market_index: 0, token_delta: -usdc_amount(100) },
            ],
        )
        .unwrap();
        let usdc = user.spot_positions.iter().find(|p| p.market_index == 0 && !p.is_available()).unwrap();
        assert_eq!(usdc.balance_type, BalanceType::Borrow);
        let maint = margin_calculation(&user, &ms, &prices, MarginRequirementType::Maintenance).unwrap();
        assert_eq!(maint.total_collateral, usdc_amount(900)); // 10 SOL * $100 * 0.9
        assert_eq!(maint.margin_requirement, usdc_amount(100) as u128);
    }

    #[test]
    fn isolated_position_is_margined_on_its_own() {
        let ms = markets();
        let mut user = empty_user();
        let usdc = ms.spot(0).unwrap();
        user.perp_positions[0] = PerpPosition {
            base_asset_amount: 10 * BASE_PRECISION as i64,
            quote_asset_amount: -usdc_amount(1_000) as i64,
            position_flag: crate::drift::accounts::POSITION_FLAG_ISOLATED,
            // $100 isolated collateral
            isolated_position_scaled_balance: (100 * QUOTE_PRECISION * 10u128.pow(13)
                / usdc.cumulative_deposit_interest) as u64,
            ..PerpPosition::empty(0)
        };
        let prices = Prices::default();
        let c = margin_calculation(&user, &ms, &prices, MarginRequirementType::Maintenance).unwrap();
        assert_eq!(c.total_collateral, 0);
        assert_eq!(c.isolated[0].collateral, usdc_amount(100));
        // 100 + 10(p-100) = 0.05*10p  →  p = 900/9.5 ≈ 94.737
        let liq = liquidation_price(&user, &ms, &prices, 0).unwrap().unwrap();
        assert!((liq - 94_736_842).abs() <= 2, "liq={liq}");
    }

    #[test]
    fn find_markets_by_name() {
        let ms = markets();
        assert_eq!(ms.find_perp("sol").unwrap().name, "SOL-PERP");
        assert_eq!(ms.find_perp("SOL-PERP").unwrap().market_index, 0);
        assert_eq!(ms.find_perp("0").unwrap().market_index, 0);
        assert!(ms.find_perp("DOGE").is_err());
        assert_eq!(ms.find_spot("usdc").unwrap().market_index, 0);
    }
}
