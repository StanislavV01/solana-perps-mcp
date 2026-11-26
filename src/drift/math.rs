//! A faithful port of the parts of Drift's on-chain margin math the risk engine
//! needs. Function names and integer semantics (rounding, precisions) follow
//! `programs/drift/src/math/*` and `state/*` in protocol-v2, so results match
//! the program to the unit. Golden values in the tests are copied from Drift's
//! own test-suite.

use super::accounts::{BalanceType, ContractType, PerpMarket, PerpPosition, SpotMarket};
use crate::{Error, Result};

pub const PRICE_PRECISION: u128 = 1_000_000;
pub const PRICE_PRECISION_I64: i64 = 1_000_000;
pub const QUOTE_PRECISION: u128 = 1_000_000;
pub const QUOTE_PRECISION_I128: i128 = 1_000_000;
pub const BASE_PRECISION: u128 = 1_000_000_000;
pub const AMM_RESERVE_PRECISION: u128 = 1_000_000_000;
pub const AMM_RESERVE_PRECISION_I128: i128 = 1_000_000_000;
pub const AMM_TO_QUOTE_PRECISION_RATIO: u128 = AMM_RESERVE_PRECISION / QUOTE_PRECISION;
pub const PRICE_TIMES_AMM_TO_QUOTE_PRECISION_RATIO: u128 = PRICE_PRECISION * AMM_TO_QUOTE_PRECISION_RATIO;
pub const MARGIN_PRECISION: u32 = 10_000;
pub const MARGIN_PRECISION_U128: u128 = 10_000;
pub const SPOT_WEIGHT_PRECISION: u32 = MARGIN_PRECISION;
pub const SPOT_WEIGHT_PRECISION_U128: u128 = 10_000;
pub const SPOT_IMF_PRECISION: u32 = 1_000_000;
pub const SPOT_IMF_PRECISION_U128: u128 = 1_000_000;
pub const PERCENTAGE_PRECISION: u128 = 1_000_000;
pub const FUNDING_RATE_BUFFER: u128 = 1_000;
pub const OPEN_ORDER_MARGIN_REQUIREMENT: u128 = QUOTE_PRECISION / 100;
pub const MAX_POSITIVE_UPNL_FOR_INITIAL_MARGIN: i128 = 100 * QUOTE_PRECISION_I128;
pub const MAX_PREDICTION_MARKET_PRICE: u128 = PRICE_PRECISION;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MarginRequirementType {
    Initial,
    Fill,
    Maintenance,
}

fn overflow() -> Error {
    Error::new("math overflow")
}

fn cast_u32(x: u128) -> Result<u32> {
    u32::try_from(x).map_err(|_| overflow())
}

/// `num_integer::Roots::nth_root(2)` — floor square root.
pub fn isqrt(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = (n as f64).sqrt() as u128;
    // Correct float error in both directions.
    while x.checked_mul(x).map_or(true, |sq| sq > n) {
        x -= 1;
    }
    while (x + 1).checked_mul(x + 1).is_some_and(|sq| sq <= n) {
        x += 1;
    }
    x
}

/// floor(a * b / d) with a 256-bit intermediate (Drift uses U192 for these).
pub fn mul_div(a: u128, b: u128, d: u128) -> Option<u128> {
    if d == 0 {
        return None;
    }
    if let Some(p) = a.checked_mul(b) {
        return Some(p / d);
    }
    // Schoolbook 128x128 -> 256 multiply in 64-bit limbs (little-endian).
    let (a0, a1) = (a as u64 as u128, a >> 64);
    let (b0, b1) = (b as u64 as u128, b >> 64);
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid = (p00 >> 64) + (p01 as u64 as u128) + (p10 as u64 as u128);
    let lo = (p00 as u64 as u128) | (mid << 64);
    let hi = p11 + (p01 >> 64) + (p10 >> 64) + (mid >> 64);
    if hi >= d {
        return None; // quotient does not fit in u128
    }
    // Restoring division of (hi:lo) by d, one bit at a time.
    let (mut rem, mut q) = (hi, 0u128);
    for i in (0..128).rev() {
        let carry = rem >> 127;
        rem = (rem << 1) | ((lo >> i) & 1);
        q <<= 1;
        if carry == 1 || rem >= d {
            rem = rem.wrapping_sub(d);
            q |= 1;
        }
    }
    Some(q)
}

/// `math::helpers::get_proportion_u128`
pub fn get_proportion_u128(value: u128, numerator: u128, denominator: u128) -> Result<u128> {
    let large = u64::MAX as u128;
    if numerator == denominator {
        Ok(value)
    } else if value >= large || numerator >= large {
        mul_div(value, numerator, denominator).ok_or_else(overflow)
    } else if numerator > denominator / 2 && denominator > numerator {
        // ceiling division, as Drift does
        let v = value.checked_mul(denominator - numerator).ok_or_else(overflow)?;
        let r = v % denominator;
        let std_value = v - r;
        Ok(value - std_value / denominator - (r > 0) as u128)
    } else {
        value.checked_mul(numerator).map(|x| x / denominator).ok_or_else(overflow)
    }
}

/// `math::margin::calculate_size_premium_liability_weight`
pub fn calculate_size_premium_liability_weight(
    size: u128, // AMM_RESERVE_PRECISION
    imf_factor: u32,
    liability_weight: u32,
    precision: u128,
    is_bounded: bool,
) -> Result<u32> {
    if imf_factor == 0 {
        return Ok(liability_weight);
    }
    let size_sqrt = isqrt(size.checked_mul(10).ok_or_else(overflow)? + 1);
    let lw = liability_weight as u128;
    let numerator = lw - lw / 5;
    let premium = size_sqrt.checked_mul(imf_factor as u128).ok_or_else(overflow)?
        / (100_000 * SPOT_IMF_PRECISION_U128 / precision);
    let weighted = cast_u32(numerator + premium)?;
    Ok(if is_bounded { liability_weight.max(weighted) } else { weighted })
}

/// `math::margin::calculate_size_discount_asset_weight`
pub fn calculate_size_discount_asset_weight(size: u128, imf_factor: u32, asset_weight: u32) -> Result<u32> {
    if imf_factor == 0 {
        return Ok(asset_weight);
    }
    let size_sqrt = isqrt(size.checked_mul(10).ok_or_else(overflow)? + 1);
    let imf_numerator = SPOT_IMF_PRECISION_U128 + SPOT_IMF_PRECISION_U128 / 10;
    let denom = SPOT_IMF_PRECISION_U128 + size_sqrt.checked_mul(imf_factor as u128).ok_or_else(overflow)? / 100_000;
    let discounted = cast_u32(imf_numerator * SPOT_WEIGHT_PRECISION_U128 / denom)?;
    Ok(asset_weight.min(discounted))
}

/// `math::margin::calc_high_leverage_mode_initial_margin_ratio_from_size`
pub fn calc_high_leverage_mode_initial_margin_ratio_from_size(
    pre_size_adj_margin_ratio: u32,
    size_adj_margin_ratio: u32,
    default_margin_ratio: u32,
) -> Result<u32> {
    use std::cmp::Ordering::*;
    Ok(match size_adj_margin_ratio.cmp(&pre_size_adj_margin_ratio) {
        Less => {
            let fifth = (pre_size_adj_margin_ratio / 5) as u128;
            let discount = PERCENTAGE_PRECISION.saturating_sub(
                (pre_size_adj_margin_ratio - size_adj_margin_ratio) as u128 * PERCENTAGE_PRECISION / fifth.max(1),
            );
            let delta = pre_size_adj_margin_ratio.saturating_sub(default_margin_ratio).max(1);
            cast_u32(get_proportion_u128(delta as u128, discount, PERCENTAGE_PRECISION)?)? + default_margin_ratio
        }
        Equal => default_margin_ratio,
        Greater => size_adj_margin_ratio,
    })
}

/// `PerpMarket::get_margin_ratio`
pub fn perp_margin_ratio(
    market: &PerpMarket,
    size: u128,
    margin_type: MarginRequirementType,
    user_high_leverage_mode: bool,
) -> Result<u32> {
    if market.is_settlement() {
        return Ok(0);
    }
    let hlm = user_high_leverage_mode && market.is_high_leverage_enabled();
    let (initial, maintenance) = if hlm {
        (market.high_leverage_margin_ratio_initial as u32, market.high_leverage_margin_ratio_maintenance as u32)
    } else {
        (market.margin_ratio_initial, market.margin_ratio_maintenance)
    };
    let default = match margin_type {
        MarginRequirementType::Initial => initial,
        MarginRequirementType::Fill => (initial + maintenance) / 2,
        MarginRequirementType::Maintenance => maintenance,
    };
    if hlm && margin_type != MarginRequirementType::Maintenance {
        let pre = match margin_type {
            MarginRequirementType::Initial => market.margin_ratio_initial,
            _ => (market.margin_ratio_initial + market.margin_ratio_maintenance) / 2,
        };
        let adj = calculate_size_premium_liability_weight(size, market.imf_factor, pre, MARGIN_PRECISION_U128, false)?;
        calc_high_leverage_mode_initial_margin_ratio_from_size(pre, adj, default)
    } else {
        let adj =
            calculate_size_premium_liability_weight(size, market.imf_factor, default, MARGIN_PRECISION_U128, true)?;
        Ok(default.max(adj))
    }
}

/// `PerpMarket::get_unrealized_asset_weight`, without the `unrealized_pnl_max_imbalance`
/// haircut (it needs AMM reserves; it only ever lowers *initial* weight).
pub fn unrealized_asset_weight(
    market: &PerpMarket,
    unrealized_pnl: i128,
    margin_type: MarginRequirementType,
) -> Result<u32> {
    if unrealized_pnl <= 0 {
        return Ok(SPOT_WEIGHT_PRECISION);
    }
    Ok(match margin_type {
        MarginRequirementType::Initial | MarginRequirementType::Fill => {
            let w = market.unrealized_pnl_initial_asset_weight;
            if w > 0 {
                calculate_size_discount_asset_weight(
                    unrealized_pnl.unsigned_abs().checked_mul(AMM_TO_QUOTE_PRECISION_RATIO).ok_or_else(overflow)?,
                    market.unrealized_pnl_imf_factor,
                    w,
                )?
            } else {
                0
            }
        }
        MarginRequirementType::Maintenance => market.unrealized_pnl_maintenance_asset_weight,
    })
}

/// `math::funding::calculate_funding_payment` — unsettled funding in QUOTE_PRECISION.
pub fn calculate_funding_payment(amm_cumulative_funding_rate: i128, position: &PerpPosition) -> Result<i64> {
    let delta = amm_cumulative_funding_rate - position.last_cumulative_funding_rate as i128;
    if delta == 0 {
        return Ok(0);
    }
    let magnitude = mul_div(delta.unsigned_abs(), position.base_asset_amount.unsigned_abs() as u128, PRICE_PRECISION)
        .ok_or_else(overflow)?
        / FUNDING_RATE_BUFFER;
    let magnitude = i128::try_from(magnitude).map_err(|_| overflow())?;
    // longs pay shorts when the rate is positive
    let sign = if position.base_asset_amount > 0 { -1 } else { 1 } * if delta > 0 { 1 } else { -1 };
    let payment = magnitude * sign / AMM_TO_QUOTE_PRECISION_RATIO as i128;
    i64::try_from(payment).map_err(|_| overflow())
}

/// Funding the position would pay/receive (unsettled), using the market side that applies.
pub fn unsettled_funding(market: &PerpMarket, position: &PerpPosition) -> Result<i64> {
    let rate = if position.base_asset_amount > 0 {
        market.cumulative_funding_rate_long
    } else {
        market.cumulative_funding_rate_short
    };
    calculate_funding_payment(rate, position)
}

/// `math::position::calculate_base_asset_value_and_pnl_with_oracle_price`
pub fn base_asset_value_and_pnl(position: &PerpPosition, oracle_price: i64) -> (u128, i128) {
    if position.base_asset_amount == 0 {
        return (0, position.quote_asset_amount as i128);
    }
    let price = oracle_price.max(0) as i128;
    let value = position.base_asset_amount as i128 * price / AMM_RESERVE_PRECISION_I128;
    (value.unsigned_abs(), value + position.quote_asset_amount as i128)
}

/// `math::position::calculate_perp_liability_value`
pub fn perp_liability_value(base_asset_amount: i128, oracle_price: i64, contract_type: ContractType) -> u128 {
    let price = oracle_price.unsigned_abs() as u128;
    if contract_type != ContractType::Prediction {
        if base_asset_amount == 0 || oracle_price <= 0 {
            return 0;
        }
        return base_asset_amount.unsigned_abs() * price / PRICE_TIMES_AMM_TO_QUOTE_PRECISION_RATIO;
    }
    if base_asset_amount < 0 {
        base_asset_amount.unsigned_abs() * MAX_PREDICTION_MARKET_PRICE.saturating_sub(price) / BASE_PRECISION
    } else {
        base_asset_amount.unsigned_abs() * price / BASE_PRECISION
    }
}

/// `PerpPosition::worst_case_liability_value` — assumes every open order on the riskier side fills.
pub fn worst_case_liability_value(
    position: &PerpPosition,
    oracle_price: i64,
    contract_type: ContractType,
) -> (i128, u128) {
    let all_bids = position.base_asset_amount as i128 + position.open_bids as i128;
    let all_asks = position.base_asset_amount as i128 + position.open_asks as i128;
    let bids_value = perp_liability_value(all_bids, oracle_price, contract_type);
    let asks_value = perp_liability_value(all_asks, oracle_price, contract_type);
    if asks_value >= bids_value {
        (all_asks, asks_value)
    } else {
        (all_bids, bids_value)
    }
}

/// `math::spot_balance::get_token_amount`
pub fn get_token_amount(balance: u128, market: &SpotMarket, balance_type: BalanceType) -> Result<u128> {
    let exp = 19u32.checked_sub(market.decimals).ok_or_else(overflow)?;
    let precision_decrease = 10u128.pow(exp);
    let (interest, ceil) = match balance_type {
        BalanceType::Deposit => (market.cumulative_deposit_interest, false),
        BalanceType::Borrow => (market.cumulative_borrow_interest, true),
    };
    let product = balance.checked_mul(interest).ok_or_else(overflow)?;
    Ok(if ceil { product.div_ceil(precision_decrease) } else { product / precision_decrease })
}

pub fn signed_token_amount(balance: u128, market: &SpotMarket, balance_type: BalanceType) -> Result<i128> {
    let amount = i128::try_from(get_token_amount(balance, market, balance_type)?).map_err(|_| overflow())?;
    Ok(if balance_type == BalanceType::Borrow { -amount } else { amount })
}

/// `math::spot_balance::get_token_value` (floor for negatives, like Drift).
pub fn get_token_value(token_amount: i128, decimals: u32, oracle_price: i64) -> Result<i128> {
    if token_amount == 0 {
        return Ok(0);
    }
    let precision = 10i128.pow(decimals);
    let v = token_amount.checked_mul(oracle_price as i128).ok_or_else(overflow)?;
    // floor for negatives, truncation for positives — div_euclid does both
    Ok(v.div_euclid(precision))
}

fn size_in_amm_precision(size: u128, decimals: u32) -> u128 {
    let size_precision = 10u128.pow(decimals);
    if size_precision > AMM_RESERVE_PRECISION {
        size / (size_precision / AMM_RESERVE_PRECISION)
    } else {
        size * AMM_RESERVE_PRECISION / size_precision
    }
}

/// `SpotMarket::get_scaled_initial_asset_weight`
pub fn scaled_initial_asset_weight(market: &SpotMarket, oracle_price: i64) -> Result<u32> {
    if market.scale_initial_asset_weight_start == 0 {
        return Ok(market.initial_asset_weight);
    }
    let deposits = get_token_amount(market.deposit_balance, market, BalanceType::Deposit)?;
    let deposit_value = get_token_value(deposits as i128, market.decimals, oracle_price)?.max(0) as u128;
    let start = market.scale_initial_asset_weight_start as u128;
    if deposit_value < start {
        Ok(market.initial_asset_weight)
    } else {
        cast_u32(market.initial_asset_weight as u128 * start / deposit_value)
    }
}

/// `SpotMarket::get_asset_weight`
pub fn spot_asset_weight(
    market: &SpotMarket,
    size: u128,
    oracle_price: i64,
    margin_type: MarginRequirementType,
) -> Result<u32> {
    let default = match margin_type {
        MarginRequirementType::Initial => scaled_initial_asset_weight(market, oracle_price)?,
        MarginRequirementType::Fill => {
            (scaled_initial_asset_weight(market, oracle_price)? + market.maintenance_asset_weight) / 2
        }
        MarginRequirementType::Maintenance => market.maintenance_asset_weight,
    };
    let sized =
        calculate_size_discount_asset_weight(size_in_amm_precision(size, market.decimals), market.imf_factor, default)?;
    Ok(sized.min(default))
}

/// `SpotMarket::get_liability_weight`
pub fn spot_liability_weight(market: &SpotMarket, size: u128, margin_type: MarginRequirementType) -> Result<u32> {
    let default = match margin_type {
        MarginRequirementType::Initial => market.initial_liability_weight,
        MarginRequirementType::Fill => (market.initial_liability_weight + market.maintenance_liability_weight) / 2,
        MarginRequirementType::Maintenance => market.maintenance_liability_weight,
    };
    let sized = calculate_size_premium_liability_weight(
        size_in_amm_precision(size, market.decimals),
        market.imf_factor,
        default,
        SPOT_WEIGHT_PRECISION_U128,
        true,
    )?;
    Ok(sized.max(default))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::codec::Pubkey;

    pub fn spot_market() -> SpotMarket {
        SpotMarket {
            pubkey: Pubkey::default(),
            oracle: Pubkey::default(),
            mint: Pubkey::default(),
            name: "TEST".into(),
            market_index: 0,
            decimals: 6,
            status: "Active".into(),
            asset_tier: "Collateral".into(),
            pool_id: 0,
            last_oracle_price: PRICE_PRECISION_I64,
            last_oracle_price_twap_5min: PRICE_PRECISION_I64,
            last_oracle_price_ts: 0,
            deposit_balance: 0,
            borrow_balance: 0,
            cumulative_deposit_interest: 10_000_000_000,
            cumulative_borrow_interest: 10_000_000_000,
            initial_asset_weight: 0,
            maintenance_asset_weight: 0,
            initial_liability_weight: 0,
            maintenance_liability_weight: 0,
            imf_factor: 0,
            scale_initial_asset_weight_start: 0,
        }
    }

    pub fn perp_market() -> PerpMarket {
        PerpMarket {
            pubkey: Pubkey::default(),
            oracle: Pubkey::default(),
            name: "TEST-PERP".into(),
            market_index: 0,
            status: "Active".into(),
            contract_type: ContractType::Perpetual,
            contract_tier: "A".into(),
            quote_spot_market_index: 0,
            pool_id: 0,
            last_oracle_price: 0,
            last_oracle_price_twap_5min: 0,
            last_oracle_price_ts: 0,
            expiry_price: 0,
            cumulative_funding_rate_long: 0,
            cumulative_funding_rate_short: 0,
            last_funding_rate: 0,
            last_24h_avg_funding_rate: 0,
            funding_period: 3600,
            base_asset_amount_long: 0,
            base_asset_amount_short: 0,
            margin_ratio_initial: 0,
            margin_ratio_maintenance: 0,
            high_leverage_margin_ratio_initial: 0,
            high_leverage_margin_ratio_maintenance: 0,
            imf_factor: 0,
            unrealized_pnl_imf_factor: 0,
            unrealized_pnl_initial_asset_weight: 0,
            unrealized_pnl_maintenance_asset_weight: 0,
            number_of_users_with_base: 0,
        }
    }

    #[test]
    fn isqrt_is_exact_floor() {
        for n in [0u128, 1, 2, 3, 4, 15, 16, 17, 10u128.pow(20), u64::MAX as u128, u128::MAX] {
            let r = isqrt(n);
            assert!(r * r <= n);
            assert!((r + 1).checked_mul(r + 1).map_or(true, |s| s > n));
        }
    }

    #[test]
    fn mul_div_matches_wide_arithmetic() {
        assert_eq!(mul_div(u128::MAX, 2, 4), Some(u128::MAX / 2));
        assert_eq!(mul_div(u128::MAX, u128::MAX, u128::MAX), Some(u128::MAX));
        assert_eq!(mul_div(1 << 100, 1 << 100, 1 << 90), Some(1 << 110));
        assert_eq!(mul_div(u128::MAX, 3, 2), None);
        assert_eq!(mul_div(7, 3, 0), None);
    }

    // Golden values from protocol-v2 math/margin/tests.rs::spot_market_asset_weight
    #[test]
    fn drift_golden_spot_asset_and_liability_weights() {
        let mut m = spot_market();
        m.initial_asset_weight = 9000;
        m.initial_liability_weight = 11000;
        let size = 1000 * QUOTE_PRECISION;
        let price = PRICE_PRECISION_I64;
        let init = MarginRequirementType::Initial;
        assert_eq!(spot_asset_weight(&m, size, price, init).unwrap(), 9000);
        assert_eq!(spot_liability_weight(&m, size, init).unwrap(), 11000);
        m.imf_factor = 10;
        assert_eq!(spot_asset_weight(&m, size, price, init).unwrap(), 9000);
        assert_eq!(spot_liability_weight(&m, size, init).unwrap(), 11000);
        assert_eq!(spot_asset_weight(&m, size * 1_000_000, price, init).unwrap(), 8357);
        m.imf_factor = 10000;
        assert_eq!(spot_asset_weight(&m, size, price, init).unwrap(), 8357);
        assert_eq!(spot_liability_weight(&m, size, init).unwrap(), 11962);
        m.imf_factor = SPOT_IMF_PRECISION / 10;
        assert_eq!(spot_asset_weight(&m, size, price, init).unwrap(), 2642);
        assert_eq!(spot_liability_weight(&m, size, init).unwrap(), 40422);
        assert_eq!(spot_liability_weight(&m, size, MarginRequirementType::Maintenance).unwrap(), 31622);

        let mut m2 = spot_market();
        m2.initial_asset_weight = 1500;
        m2.maintenance_asset_weight = 7500;
        m2.initial_liability_weight = 15000;
        m2.maintenance_liability_weight = 12500;
        let size = 100000 * QUOTE_PRECISION;
        let price = PRICE_PRECISION_I64 / 2;
        assert_eq!(spot_asset_weight(&m2, size, price, init).unwrap(), 1500);
        assert_eq!(spot_asset_weight(&m2, size, price, MarginRequirementType::Fill).unwrap(), 4500);
        assert_eq!(spot_asset_weight(&m2, size, price, MarginRequirementType::Maintenance).unwrap(), 7500);
        m2.imf_factor = SPOT_IMF_PRECISION / 10;
        for t in [init, MarginRequirementType::Fill, MarginRequirementType::Maintenance] {
            assert_eq!(spot_asset_weight(&m2, size, price, t).unwrap(), 337);
        }
    }

    // protocol-v2 math/margin/tests.rs::calculate_user_equity_value_tests
    #[test]
    fn drift_golden_unrealized_asset_weight() {
        let mut m = perp_market();
        m.imf_factor = 1000;
        m.unrealized_pnl_imf_factor = 1000;
        m.unrealized_pnl_initial_asset_weight = 10000;
        m.unrealized_pnl_maintenance_asset_weight = 10000;
        assert_eq!(unrealized_asset_weight(&m, 22699050905, MarginRequirementType::Initial).unwrap(), 9559);
        assert_eq!(unrealized_asset_weight(&m, -5, MarginRequirementType::Initial).unwrap(), 10000);
        assert_eq!(unrealized_asset_weight(&m, 5, MarginRequirementType::Maintenance).unwrap(), 10000);
    }

    #[test]
    fn size_premium_grows_with_size() {
        // 1,000 SOL with imf 0.001 on a 10% ratio
        let small =
            calculate_size_premium_liability_weight(BASE_PRECISION, 1000, 1000, MARGIN_PRECISION_U128, true).unwrap();
        let big = calculate_size_premium_liability_weight(
            1_000_000 * BASE_PRECISION,
            1000,
            1000,
            MARGIN_PRECISION_U128,
            true,
        )
        .unwrap();
        assert_eq!(small, 1000);
        assert!(big > 1000, "big={big}");
    }

    #[test]
    fn funding_direction() {
        let mut p = PerpPosition::empty(0);
        p.base_asset_amount = 10 * BASE_PRECISION as i64; // 10 long
                                                          // cumulative long funding rose by $0.01 per unit (FUNDING_RATE_PRECISION 1e9)
        let rate = 10_000_000i128;
        assert_eq!(calculate_funding_payment(rate, &p).unwrap(), -100_000); // pays $0.10
        p.base_asset_amount = -p.base_asset_amount;
        assert_eq!(calculate_funding_payment(rate, &p).unwrap(), 100_000); // receives
    }

    #[test]
    fn prediction_market_liability() {
        let one = BASE_PRECISION as i128;
        // long 1 share @ $0.30 risks $0.30; short risks $0.70
        assert_eq!(perp_liability_value(one, 300_000, ContractType::Prediction), 300_000);
        assert_eq!(perp_liability_value(-one, 300_000, ContractType::Prediction), 700_000);
        assert_eq!(perp_liability_value(one, 300_000, ContractType::Perpetual), 300_000);
    }

    #[test]
    fn hlm_ratio_interpolates() {
        assert_eq!(calc_high_leverage_mode_initial_margin_ratio_from_size(500, 500, 200).unwrap(), 200);
        assert_eq!(calc_high_leverage_mode_initial_margin_ratio_from_size(500, 600, 200).unwrap(), 600);
        let mid = calc_high_leverage_mode_initial_margin_ratio_from_size(500, 450, 200).unwrap();
        assert!(mid > 200 && mid < 500, "{mid}");
    }
}
