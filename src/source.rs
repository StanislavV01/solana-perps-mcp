//! Where account data comes from: a live RPC node, or a directory of dumps.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::codec::{b64_decode, Pubkey};
use crate::drift::accounts::{kind_of, PerpMarket, SpotMarket, User};
use crate::drift::layout::{perp_market, spot_market, user};
use crate::drift::program_id;
use crate::risk::Markets;
use crate::rpc::{Filter, RpcClient};
use crate::{Error, Result};

pub trait Source: Send + Sync {
    /// Every perp and spot market.
    fn markets(&self) -> Result<Markets>;
    /// A user (sub)account by its address.
    fn user(&self, address: &Pubkey) -> Result<User>;
    /// All sub-accounts owned by a wallet, sorted by sub-account id.
    fn users_by_authority(&self, authority: &Pubkey) -> Result<Vec<(Pubkey, User)>>;
    /// Human-readable description for diagnostics.
    fn describe(&self) -> String;
}

pub struct RpcSource {
    rpc: RpcClient,
    ttl: Duration,
    cache: Mutex<Option<(Instant, Markets)>>,
}

impl RpcSource {
    pub fn new(rpc: RpcClient) -> RpcSource {
        RpcSource { rpc, ttl: Duration::from_secs(15), cache: Mutex::new(None) }
    }

    fn fetch_markets(&self) -> Result<Markets> {
        let program = program_id();
        let mut markets = Markets::default();
        let perps = self.rpc.get_program_accounts(
            &program,
            &[
                Filter::DataSize(perp_market::SIZE),
                Filter::Memcmp { offset: 0, bytes: perp_market::DISCRIMINATOR.to_vec() },
            ],
        )?;
        for (_, data) in perps {
            let m = PerpMarket::decode(&data)?;
            markets.perp.insert(m.market_index, m);
        }
        let spots = self.rpc.get_program_accounts(
            &program,
            &[
                Filter::DataSize(spot_market::SIZE),
                Filter::Memcmp { offset: 0, bytes: spot_market::DISCRIMINATOR.to_vec() },
            ],
        )?;
        for (_, data) in spots {
            let m = SpotMarket::decode(&data)?;
            markets.spot.insert(m.market_index, m);
        }
        if markets.perp.is_empty() || markets.spot.is_empty() {
            return Err(Error::new(
                "RPC returned no Drift markets — is this a mainnet RPC that serves getProgramAccounts?",
            ));
        }
        Ok(markets)
    }
}

impl Source for RpcSource {
    fn markets(&self) -> Result<Markets> {
        let mut cache = self.cache.lock().map_err(|_| Error::new("market cache poisoned"))?;
        if let Some((at, m)) = cache.as_ref() {
            if at.elapsed() < self.ttl {
                return Ok(m.clone());
            }
        }
        let fresh = self.fetch_markets()?;
        *cache = Some((Instant::now(), fresh.clone()));
        Ok(fresh)
    }

    fn user(&self, address: &Pubkey) -> Result<User> {
        let data =
            self.rpc.get_account(address)?.ok_or_else(|| Error::new(format!("account {address} does not exist")))?;
        match kind_of(&data) {
            Some("User") => User::decode(&data),
            _ => Err(Error::new(format!(
                "{address} is not a Drift user account — pass the wallet as `authority` instead"
            ))),
        }
    }

    fn users_by_authority(&self, authority: &Pubkey) -> Result<Vec<(Pubkey, User)>> {
        let found = self.rpc.get_program_accounts(
            &program_id(),
            &[
                Filter::DataSize(user::SIZE),
                Filter::Memcmp { offset: 0, bytes: user::DISCRIMINATOR.to_vec() },
                Filter::Memcmp { offset: user::AUTHORITY.0, bytes: authority.0.to_vec() },
            ],
        )?;
        let mut users = found.into_iter().map(|(k, d)| Ok((k, User::decode(&d)?))).collect::<Result<Vec<_>>>()?;
        users.sort_by_key(|(_, u)| u.sub_account_id);
        Ok(users)
    }

    fn describe(&self) -> String {
        format!("rpc {}", redact_url(&self.rpc.url))
    }
}

/// Hide API keys in RPC URLs (`?api-key=…`, path tokens) when echoing them back.
pub fn redact_url(url: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    let mut parts: Vec<String> = base.split('/').map(String::from).collect();
    for p in parts.iter_mut().skip(3) {
        if p.len() >= 20 {
            *p = "…".into();
        }
    }
    let mut out = parts.join("/");
    if url.contains('?') {
        out.push_str("?…");
    }
    out
}

/// Accounts loaded from `*.b64` files (one base64 account per file).
/// File stems are used as addresses when they are valid base58 pubkeys.
pub struct FixtureSource {
    dir: String,
    markets: Markets,
    users: BTreeMap<Pubkey, User>,
}

impl FixtureSource {
    pub fn load(dir: impl AsRef<Path>) -> Result<FixtureSource> {
        let dir = dir.as_ref();
        let mut markets = Markets::default();
        let mut users = BTreeMap::new();
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| Error::new(format!("cannot read {}: {e}", dir.display())))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "b64"))
            .collect();
        entries.sort();
        for (i, path) in entries.iter().enumerate() {
            let text = std::fs::read_to_string(path)?;
            let data = b64_decode(&text).ok_or_else(|| Error::new(format!("{}: not base64", path.display())))?;
            match kind_of(&data) {
                Some("User") => {
                    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                    // Fixtures without a real address get a stable synthetic one.
                    let key = Pubkey::parse(stem).unwrap_or_else(|_| {
                        let mut k = [0u8; 32];
                        k[0] = 0xF1;
                        k[31] = i as u8;
                        Pubkey(k)
                    });
                    users.insert(key, User::decode(&data)?);
                }
                Some("PerpMarket") => {
                    let m = PerpMarket::decode(&data)?;
                    markets.perp.insert(m.market_index, m);
                }
                Some("SpotMarket") => {
                    let m = SpotMarket::decode(&data)?;
                    markets.spot.insert(m.market_index, m);
                }
                _ => return Err(Error::new(format!("{}: not a Drift User/PerpMarket/SpotMarket", path.display()))),
            }
        }
        Ok(FixtureSource { dir: dir.display().to_string(), markets, users })
    }

    pub fn user_addresses(&self) -> Vec<Pubkey> {
        self.users.keys().copied().collect()
    }
}

impl Source for FixtureSource {
    fn markets(&self) -> Result<Markets> {
        Ok(self.markets.clone())
    }

    fn user(&self, address: &Pubkey) -> Result<User> {
        self.users.get(address).cloned().ok_or_else(|| Error::new(format!("no fixture for user {address}")))
    }

    fn users_by_authority(&self, authority: &Pubkey) -> Result<Vec<(Pubkey, User)>> {
        let mut v: Vec<_> =
            self.users.iter().filter(|(_, u)| u.authority == *authority).map(|(k, u)| (*k, u.clone())).collect();
        v.sort_by_key(|(_, u)| u.sub_account_id);
        Ok(v)
    }

    fn describe(&self) -> String {
        format!("fixtures {}", self.dir)
    }
}

impl Source for Box<dyn Source> {
    fn markets(&self) -> Result<Markets> {
        (**self).markets()
    }
    fn user(&self, address: &Pubkey) -> Result<User> {
        (**self).user(address)
    }
    fn users_by_authority(&self, authority: &Pubkey) -> Result<Vec<(Pubkey, User)>> {
        (**self).users_by_authority(authority)
    }
    fn describe(&self) -> String {
        (**self).describe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys() {
        assert_eq!(redact_url("https://mainnet.helius-rpc.com/?api-key=abc"), "https://mainnet.helius-rpc.com/?…");
        assert_eq!(
            redact_url("https://solana-mainnet.g.alchemy.com/v2/AbCdEfGhIjKlMnOpQrStUvWx"),
            "https://solana-mainnet.g.alchemy.com/v2/…"
        );
        assert_eq!(redact_url("https://api.mainnet-beta.solana.com"), "https://api.mainnet-beta.solana.com");
    }
}
