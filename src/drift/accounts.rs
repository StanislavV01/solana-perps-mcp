//! Typed views of Drift's zero-copy accounts, decoded with offsets generated
//! from the IDL (see `layout.rs`). Only the fields the risk engine reads are kept.

use super::layout::{
    self as l, perp_market as pm, perp_position as pp, spot_market as sm, spot_position as sp, user as u,
};
use crate::codec::Pubkey;
use crate::{Error, Result};

fn field(data: &[u8], (off, len): (usize, usize)) -> &[u8] {
    &data[off..off + len]
}

macro_rules! reader {
    ($name:ident, $t:ty) => {
        fn $name(data: &[u8], f: (usize, usize)) -> $t {
            let b = field(data, f);
            debug_assert_eq!(b.len(), std::mem::size_of::<$t>());
            <$t>::from_le_bytes(b.try_into().expect("layout size"))
        }
    };
}
reader!(rd_u8, u8);
reader!(rd_u16, u16);
reader!(rd_u32, u32);
reader!(rd_u64, u64);
reader!(rd_i64, i64);
reader!(rd_u128, u128);
reader!(rd_i128, i128);

fn rd_key(data: &[u8], f: (usize, usize)) -> Pubkey {
    Pubkey::from_slice(field(data, f))
}

fn rd_name(data: &[u8], f: (usize, usize)) -> String {
    String::from_utf8_lossy(field(data, f)).trim_end_matches(['\0', ' ']).to_string()
}

fn variant(names: &[&str], i: u8) -> String {
    names.get(i as usize).map(|s| s.to_string()).unwrap_or_else(|| format!("Unknown({i})"))
}

fn check(data: &[u8], size: usize, disc: [u8; 8], what: &str) -> Result<()> {
    if data.len() != size {
        return Err(Error::new(format!("{what}: expected {size} bytes, got {}", data.len())));
    }
    if data[..8] != disc {
        return Err(Error::new(format!("{what}: account discriminator mismatch (not a Drift {what})")));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractType {
    Perpetual,
    Future,
    Prediction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginMode {
    Default,
    HighLeverage,
    HighLeverageMaintenance,
}

#[derive(Clone, Debug)]
pub struct PerpPosition {
    pub market_index: u16,
    pub base_asset_amount: i64,
    pub quote_asset_amount: i64,
    pub quote_break_even_amount: i64,
    pub quote_entry_amount: i64,
    pub last_cumulative_funding_rate: i64,
    pub open_bids: i64,
    pub open_asks: i64,
    pub settled_pnl: i64,
    pub lp_shares: u64,
    pub isolated_position_scaled_balance: u64,
    pub max_margin_ratio: u16,
    pub open_orders: u8,
    pub position_flag: u8,
}

pub const POSITION_FLAG_ISOLATED: u8 = 0b001;
pub const POSITION_FLAG_BEING_LIQUIDATED: u8 = 0b010;
pub const POSITION_FLAG_BANKRUPT: u8 = 0b100;

impl PerpPosition {
    pub fn empty(market_index: u16) -> PerpPosition {
        PerpPosition {
            market_index,
            base_asset_amount: 0,
            quote_asset_amount: 0,
            quote_break_even_amount: 0,
            quote_entry_amount: 0,
            last_cumulative_funding_rate: 0,
            open_bids: 0,
            open_asks: 0,
            settled_pnl: 0,
            lp_shares: 0,
            isolated_position_scaled_balance: 0,
            max_margin_ratio: 0,
            open_orders: 0,
            position_flag: 0,
        }
    }

    fn decode(b: &[u8]) -> PerpPosition {
        PerpPosition {
            market_index: rd_u16(b, pp::MARKET_INDEX),
            base_asset_amount: rd_i64(b, pp::BASE_ASSET_AMOUNT),
            quote_asset_amount: rd_i64(b, pp::QUOTE_ASSET_AMOUNT),
            quote_break_even_amount: rd_i64(b, pp::QUOTE_BREAK_EVEN_AMOUNT),
            quote_entry_amount: rd_i64(b, pp::QUOTE_ENTRY_AMOUNT),
            last_cumulative_funding_rate: rd_i64(b, pp::LAST_CUMULATIVE_FUNDING_RATE),
            open_bids: rd_i64(b, pp::OPEN_BIDS),
            open_asks: rd_i64(b, pp::OPEN_ASKS),
            settled_pnl: rd_i64(b, pp::SETTLED_PNL),
            lp_shares: rd_u64(b, pp::LP_SHARES),
            isolated_position_scaled_balance: rd_u64(b, pp::ISOLATED_POSITION_SCALED_BALANCE),
            max_margin_ratio: rd_u16(b, pp::MAX_MARGIN_RATIO),
            open_orders: rd_u8(b, pp::OPEN_ORDERS),
            position_flag: rd_u8(b, pp::POSITION_FLAG),
        }
    }

    pub fn is_isolated(&self) -> bool {
        self.position_flag & POSITION_FLAG_ISOLATED != 0
    }

    pub fn has_open_order(&self) -> bool {
        self.open_orders != 0 || self.open_bids != 0 || self.open_asks != 0
    }

    /// Mirrors `PerpPosition::is_available` in Drift: an unused slot.
    pub fn is_available(&self) -> bool {
        self.base_asset_amount == 0
            && !self.has_open_order()
            && self.quote_asset_amount == 0
            && self.isolated_position_scaled_balance == 0
            && self.position_flag & POSITION_FLAG_BEING_LIQUIDATED == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BalanceType {
    Deposit,
    Borrow,
}

#[derive(Clone, Debug)]
pub struct SpotPosition {
    pub market_index: u16,
    pub scaled_balance: u64,
    pub balance_type: BalanceType,
    pub open_bids: i64,
    pub open_asks: i64,
    pub open_orders: u8,
}

impl SpotPosition {
    fn decode(b: &[u8]) -> SpotPosition {
        SpotPosition {
            market_index: rd_u16(b, sp::MARKET_INDEX),
            scaled_balance: rd_u64(b, sp::SCALED_BALANCE),
            balance_type: if rd_u8(b, sp::BALANCE_TYPE) == 1 { BalanceType::Borrow } else { BalanceType::Deposit },
            open_bids: rd_i64(b, sp::OPEN_BIDS),
            open_asks: rd_i64(b, sp::OPEN_ASKS),
            open_orders: rd_u8(b, sp::OPEN_ORDERS),
        }
    }

    pub fn is_available(&self) -> bool {
        self.scaled_balance == 0 && self.open_orders == 0
    }
}

#[derive(Clone, Debug)]
pub struct User {
    pub authority: Pubkey,
    pub delegate: Pubkey,
    pub name: String,
    pub sub_account_id: u16,
    pub status: u8,
    pub max_margin_ratio: u32,
    pub margin_mode: MarginMode,
    pub pool_id: u8,
    pub spot_positions: Vec<SpotPosition>,
    pub perp_positions: Vec<PerpPosition>,
}

pub const USER_STATUS_BEING_LIQUIDATED: u8 = 0b0001;
pub const USER_STATUS_BANKRUPT: u8 = 0b0010;
pub const USER_STATUS_REDUCE_ONLY: u8 = 0b0100;

impl User {
    pub fn decode(data: &[u8]) -> Result<User> {
        check(data, u::SIZE, u::DISCRIMINATOR, "User")?;
        let spot = field(data, u::SPOT_POSITIONS);
        let perp = field(data, u::PERP_POSITIONS);
        Ok(User {
            authority: rd_key(data, u::AUTHORITY),
            delegate: rd_key(data, u::DELEGATE),
            name: rd_name(data, u::NAME),
            sub_account_id: rd_u16(data, u::SUB_ACCOUNT_ID),
            status: rd_u8(data, u::STATUS),
            max_margin_ratio: rd_u32(data, u::MAX_MARGIN_RATIO),
            margin_mode: match rd_u8(data, u::MARGIN_MODE) {
                1 => MarginMode::HighLeverage,
                2 => MarginMode::HighLeverageMaintenance,
                _ => MarginMode::Default,
            },
            pool_id: rd_u8(data, u::POOL_ID),
            spot_positions: spot.chunks(sp::SIZE).map(SpotPosition::decode).collect(),
            perp_positions: perp.chunks(pp::SIZE).map(PerpPosition::decode).collect(),
        })
    }

    pub fn status_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.status & USER_STATUS_BEING_LIQUIDATED != 0 {
            out.push("being_liquidated");
        }
        if self.status & USER_STATUS_BANKRUPT != 0 {
            out.push("bankrupt");
        }
        if self.status & USER_STATUS_REDUCE_ONLY != 0 {
            out.push("reduce_only");
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct PerpMarket {
    pub pubkey: Pubkey,
    pub oracle: Pubkey,
    pub name: String,
    pub market_index: u16,
    pub status: String,
    pub contract_type: ContractType,
    pub contract_tier: String,
    pub quote_spot_market_index: u16,
    pub pool_id: u8,
    /// Last oracle price Drift cached on the market (PRICE_PRECISION, 1e6).
    pub last_oracle_price: i64,
    pub last_oracle_price_twap_5min: i64,
    pub last_oracle_price_ts: i64,
    pub expiry_price: i64,
    pub cumulative_funding_rate_long: i128,
    pub cumulative_funding_rate_short: i128,
    pub last_funding_rate: i64,
    pub last_24h_avg_funding_rate: i64,
    pub funding_period: i64,
    pub base_asset_amount_long: i128,
    pub base_asset_amount_short: i128,
    pub margin_ratio_initial: u32,
    pub margin_ratio_maintenance: u32,
    pub high_leverage_margin_ratio_initial: u16,
    pub high_leverage_margin_ratio_maintenance: u16,
    pub imf_factor: u32,
    pub unrealized_pnl_imf_factor: u32,
    pub unrealized_pnl_initial_asset_weight: u32,
    pub unrealized_pnl_maintenance_asset_weight: u32,
    pub number_of_users_with_base: u32,
}

impl PerpMarket {
    pub fn decode(data: &[u8]) -> Result<PerpMarket> {
        check(data, pm::SIZE, pm::DISCRIMINATOR, "PerpMarket")?;
        Ok(PerpMarket {
            pubkey: rd_key(data, pm::PUBKEY),
            oracle: rd_key(data, pm::AMM_ORACLE),
            name: rd_name(data, pm::NAME),
            market_index: rd_u16(data, pm::MARKET_INDEX),
            status: variant(&l::MARKET_STATUS_VARIANTS, rd_u8(data, pm::STATUS)),
            contract_type: match rd_u8(data, pm::CONTRACT_TYPE) {
                1 => ContractType::Future,
                2 => ContractType::Prediction,
                _ => ContractType::Perpetual,
            },
            contract_tier: variant(&l::CONTRACT_TIER_VARIANTS, rd_u8(data, pm::CONTRACT_TIER)),
            quote_spot_market_index: rd_u16(data, pm::QUOTE_SPOT_MARKET_INDEX),
            pool_id: rd_u8(data, pm::POOL_ID),
            last_oracle_price: rd_i64(data, pm::AMM_HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE),
            last_oracle_price_twap_5min: rd_i64(data, pm::AMM_HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE_TWAP_5MIN),
            last_oracle_price_ts: rd_i64(data, pm::AMM_HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE_TWAP_TS),
            expiry_price: rd_i64(data, pm::EXPIRY_PRICE),
            cumulative_funding_rate_long: rd_i128(data, pm::AMM_CUMULATIVE_FUNDING_RATE_LONG),
            cumulative_funding_rate_short: rd_i128(data, pm::AMM_CUMULATIVE_FUNDING_RATE_SHORT),
            last_funding_rate: rd_i64(data, pm::AMM_LAST_FUNDING_RATE),
            last_24h_avg_funding_rate: rd_i64(data, pm::AMM_LAST_24H_AVG_FUNDING_RATE),
            funding_period: rd_i64(data, pm::AMM_FUNDING_PERIOD),
            base_asset_amount_long: rd_i128(data, pm::AMM_BASE_ASSET_AMOUNT_LONG),
            base_asset_amount_short: rd_i128(data, pm::AMM_BASE_ASSET_AMOUNT_SHORT),
            margin_ratio_initial: rd_u32(data, pm::MARGIN_RATIO_INITIAL),
            margin_ratio_maintenance: rd_u32(data, pm::MARGIN_RATIO_MAINTENANCE),
            high_leverage_margin_ratio_initial: rd_u16(data, pm::HIGH_LEVERAGE_MARGIN_RATIO_INITIAL),
            high_leverage_margin_ratio_maintenance: rd_u16(data, pm::HIGH_LEVERAGE_MARGIN_RATIO_MAINTENANCE),
            imf_factor: rd_u32(data, pm::IMF_FACTOR),
            unrealized_pnl_imf_factor: rd_u32(data, pm::UNREALIZED_PNL_IMF_FACTOR),
            unrealized_pnl_initial_asset_weight: rd_u32(data, pm::UNREALIZED_PNL_INITIAL_ASSET_WEIGHT),
            unrealized_pnl_maintenance_asset_weight: rd_u32(data, pm::UNREALIZED_PNL_MAINTENANCE_ASSET_WEIGHT),
            number_of_users_with_base: rd_u32(data, pm::NUMBER_OF_USERS_WITH_BASE),
        })
    }

    pub fn is_settlement(&self) -> bool {
        self.status == "Settlement"
    }

    pub fn is_high_leverage_enabled(&self) -> bool {
        self.high_leverage_margin_ratio_initial != 0 && self.high_leverage_margin_ratio_maintenance != 0
    }
}

#[derive(Clone, Debug)]
pub struct SpotMarket {
    pub pubkey: Pubkey,
    pub oracle: Pubkey,
    pub mint: Pubkey,
    pub name: String,
    pub market_index: u16,
    pub decimals: u32,
    pub status: String,
    pub asset_tier: String,
    pub pool_id: u8,
    pub last_oracle_price: i64,
    pub last_oracle_price_twap_5min: i64,
    pub last_oracle_price_ts: i64,
    pub deposit_balance: u128,
    pub borrow_balance: u128,
    pub cumulative_deposit_interest: u128,
    pub cumulative_borrow_interest: u128,
    pub initial_asset_weight: u32,
    pub maintenance_asset_weight: u32,
    pub initial_liability_weight: u32,
    pub maintenance_liability_weight: u32,
    pub imf_factor: u32,
    pub scale_initial_asset_weight_start: u64,
}

impl SpotMarket {
    pub fn decode(data: &[u8]) -> Result<SpotMarket> {
        check(data, sm::SIZE, sm::DISCRIMINATOR, "SpotMarket")?;
        Ok(SpotMarket {
            pubkey: rd_key(data, sm::PUBKEY),
            oracle: rd_key(data, sm::ORACLE),
            mint: rd_key(data, sm::MINT),
            name: rd_name(data, sm::NAME),
            market_index: rd_u16(data, sm::MARKET_INDEX),
            decimals: rd_u32(data, sm::DECIMALS),
            status: variant(&l::MARKET_STATUS_VARIANTS, rd_u8(data, sm::STATUS)),
            asset_tier: variant(&l::ASSET_TIER_VARIANTS, rd_u8(data, sm::ASSET_TIER)),
            pool_id: rd_u8(data, sm::POOL_ID),
            last_oracle_price: rd_i64(data, sm::HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE),
            last_oracle_price_twap_5min: rd_i64(data, sm::HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE_TWAP_5MIN),
            last_oracle_price_ts: rd_i64(data, sm::HISTORICAL_ORACLE_DATA_LAST_ORACLE_PRICE_TWAP_TS),
            deposit_balance: rd_u128(data, sm::DEPOSIT_BALANCE),
            borrow_balance: rd_u128(data, sm::BORROW_BALANCE),
            cumulative_deposit_interest: rd_u128(data, sm::CUMULATIVE_DEPOSIT_INTEREST),
            cumulative_borrow_interest: rd_u128(data, sm::CUMULATIVE_BORROW_INTEREST),
            initial_asset_weight: rd_u32(data, sm::INITIAL_ASSET_WEIGHT),
            maintenance_asset_weight: rd_u32(data, sm::MAINTENANCE_ASSET_WEIGHT),
            initial_liability_weight: rd_u32(data, sm::INITIAL_LIABILITY_WEIGHT),
            maintenance_liability_weight: rd_u32(data, sm::MAINTENANCE_LIABILITY_WEIGHT),
            imf_factor: rd_u32(data, sm::IMF_FACTOR),
            scale_initial_asset_weight_start: rd_u64(data, sm::SCALE_INITIAL_ASSET_WEIGHT_START),
        })
    }
}

/// Which Drift account a raw buffer holds, by discriminator.
pub fn kind_of(data: &[u8]) -> Option<&'static str> {
    let d = data.get(..8)?;
    if d == u::DISCRIMINATOR {
        Some("User")
    } else if d == pm::DISCRIMINATOR {
        Some("PerpMarket")
    } else if d == sm::DISCRIMINATOR {
        Some("SpotMarket")
    } else {
        None
    }
}
