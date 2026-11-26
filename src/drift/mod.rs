//! Drift Protocol v2 (dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH).

pub mod accounts;
#[rustfmt::skip]
pub mod layout;
pub mod math;

use crate::codec::Pubkey;

pub const PROGRAM_ID: &str = "dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH";

pub fn program_id() -> Pubkey {
    Pubkey::parse(PROGRAM_ID).expect("valid program id")
}
