# Mainnet account fixtures

Each directory is one consistent set of Drift v2 mainnet accounts (one `User` plus the
`PerpMarket` / `SpotMarket` accounts it touches), stored as base64, one account per file.

They are taken verbatim from the test-suite of
[drift-labs/protocol-v2](https://github.com/drift-labs/protocol-v2) (Apache-2.0) at commit
`13e8e9b8d614f3b62e3a65a8c372c819e6529aeb`:

| Set | Source test | What it is |
|---|---|---|
| `swift/` | `programs/drift/src/math/orders/tests.rs` | High-leverage-mode account: BTC-PERP and JUP-PERP longs, wBTC collateral, USDC borrow |
| `liq_perp/` | `programs/drift/src/controller/liquidation/tests.rs` | Long on the settled `KAMALA-POPULAR-VOTE-2024-BET` prediction market, liquidated in Drift's test |
| `liq_spot/` | `programs/drift/src/controller/liquidation/tests.rs` | "Super Stake JitoSOL" loop flagged as being liquidated |

User dumps have no address in the source tests, so `FixtureSource` and `tools/mock_rpc.py`
assign a stable synthetic one. Look the account up by its wallet (`authority`) instead.
Oracle prices are the values cached on the market accounts when the dumps were taken.
