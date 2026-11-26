<div align="center">

# 📉 solana-perps-mcp

**Your agent can see your perps before it touches them.**

An [MCP](https://modelcontextprotocol.io) server, written in Rust, that gives Claude, Cursor or any MCP client
read-only, risk-aware access to **Drift** perpetuals on Solana. It reports positions, margin, health and
**liquidation prices**, and it runs **what-if simulations** before anyone signs a transaction.

![Rust](https://img.shields.io/badge/Rust-stdlib_only-B7410E?style=flat&logo=rust&logoColor=white)
![MCP](https://img.shields.io/badge/MCP-2025--06--18-6366F1?style=flat)
![Solana](https://img.shields.io/badge/Solana-Drift_v2-14F195?style=flat&logo=solana&logoColor=black)
![deps](https://img.shields.io/badge/dependencies-0-blue?style=flat)
![Read-only](https://img.shields.io/badge/read--only-no_keys-22C55E?style=flat)
[![CI](https://github.com/StanislavV01/solana-perps-mcp/actions/workflows/ci.yml/badge.svg)](https://github.com/StanislavV01/solana-perps-mcp/actions)

</div>

---

## Why

LLM agents are starting to trade, but they can't see margin. Ask one to "add 5x to my SOL long" and it has
no way to know the request moves your liquidation price 9% closer. `solana-perps-mcp` gives the agent the
same view of the account that Drift's liquidator has:

> *"How far can BTC fall before I'm liquidated?"*
> *"If I close half my JUP and withdraw 500 USDC, what's my health?"*
> *"Show me a −30% crash across everything I hold."*

It has no private keys and does no signing. The agent looks and simulates; the human decides.

## What makes it different

- **The math is Drift's, not an approximation.** Margin requirements, IMF size premiums, unrealized-PnL
  weights, funding, spot asset and liability weights, isolated positions and high-leverage mode are
  line-by-line ports of `protocol-v2`'s on-chain Rust. The tests assert **Drift's own golden values** to the
  unit, e.g. `margin_requirement == 13555327867` for the BTC short in `calculate_user_equity_value_tests`.
- **Account layouts are generated, not hand-typed.** `tools/gen_layout.py` reads Drift's Anchor IDL and emits
  byte offsets and discriminators. It also checks that the fields sum to the on-chain account size, which
  catches any hidden padding. After a protocol upgrade you regenerate and diff.
- **Tested on real mainnet accounts.** The fixtures are `User`/`PerpMarket`/`SpotMarket` dumps from Drift's
  own test-suite: a high-leverage BTC + JUP book, a JitoSOL loop under liquidation, and a 2024 election
  prediction market.
- **Liquidation price is the exact boundary.** It is found by bisection over the real margin function, so it
  covers cross-collateral effects: SOL collateral backing a SOL-PERP long moves with the same oracle. Tests
  check that the account is solvent at the reported price and liquidatable one tick ($0.000001) past it.
- **Zero dependencies.** A 650 KB static binary with only the Rust standard library: its own JSON (exact
  integers, so no f64 in money paths), base58/base64, and JSON-RPC. HTTPS goes through the system `curl`.

## Tools

| Tool | What it does |
|---|---|
| `list_markets` | Perp and spot markets: oracle price, funding (hourly and APR), open interest, max leverage, margin ratios, collateral weights, utilization. |
| `get_account` | Wallet or user account → equity, collateral, maintenance/initial margin, free collateral, **health 0–100**, leverage, and every position with entry, break-even, PnL, unsettled funding and **liquidation price + distance**. |
| `liquidation_price` | The oracle price at which the account (or an isolated position) hits maintenance margin. |
| `simulate` | Chain price moves, trades (with optional fees), deposits and withdrawals, then compare **before vs after** and get a verdict: would Drift accept it, is it risk-reducing, is the account liquidatable. |
| `stress_test` | A ladder of price shocks (default −50%…+50%), correlated across every asset you hold or applied to a single market, showing health and liquidatability at each step. |

All tools are annotated `readOnlyHint: true`. Tool errors are returned as `isError` results the model can
read and recover from, not as protocol failures.

## Demo

On a real Drift account: a high-leverage BTC + JUP book backed by wBTC.

```text
> get_account 7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc

health 42% · equity $2,005.65 · leverage 20.25x · free collateral $31.64
BTC-PERP  long 0.3     entry 104,576.08  oracle 104,966.77  liq 101,475.84  (−3.33%)
JUP-PERP  long 20,000  entry 0.412223    oracle 0.417377    liq 0.362428    (−13.17%)
warning: account uses HighLeverage margin mode

> simulate: close the JUP long
health 42% → 60% · free collateral $31.64 → $866.40 · BTC liq 101,475 → 99,959
verdict: risk_reducing, would_be_accepted

> simulate: BTC −10%
health 0% · total collateral −$650.85 · verdict: liquidatable

> stress_test (all assets together)
 move   health  collateral    liquidatable
 −5%      0%    $379.60       yes
  0%     42%    $2,498.15     no
 +5%     68%    $4,616.69     no
```

## Quick start

```bash
git clone https://github.com/StanislavV01/solana-perps-mcp && cd solana-perps-mcp
cargo build --release          # no crates to download
./target/release/solana-perps-mcp --fixtures tests/fixtures/swift markets   # try it offline
```

**Claude Code**

```bash
claude mcp add solana-perps -e SOLANA_RPC_URL=https://your-rpc -- /path/to/solana-perps-mcp
```

**Claude Desktop / Cursor** (`claude_desktop_config.json` / `.cursor/mcp.json`)

```json
{
  "mcpServers": {
    "solana-perps": {
      "command": "/path/to/solana-perps-mcp",
      "env": { "SOLANA_RPC_URL": "https://mainnet.helius-rpc.com/?api-key=…" }
    }
  }
}
```

Use an RPC that serves `getProgramAccounts` (Helius, Triton, QuickNode…). The public endpoint often
rate-limits it. API keys in the URL are redacted from anything the server prints.

**From the shell**: every tool is also a CLI command:

```bash
solana-perps-mcp account <WALLET_OR_USER> [SUB_ID]
solana-perps-mcp markets perp sol
solana-perps-mcp call simulate '{"account":"<WALLET>","changes":[{"type":"price","market":"SOL","change_pct":-20}]}'
```

## Architecture

```mermaid
flowchart LR
    A[Claude / Cursor / any MCP client] -- stdio JSON-RPC --> S[mcp.rs]
    S --> T[tools.rs<br/>exact decimals in/out]
    T --> R[risk.rs<br/>margin calc · health · liq price · what-if]
    R --> M[drift/math.rs<br/>port of protocol-v2 math]
    T --> SRC[source.rs]
    SRC --> RPC[rpc.rs<br/>getProgramAccounts / getMultipleAccounts]
    SRC --> FX[fixtures<br/>*.b64 dumps]
    RPC --> D[drift/accounts.rs]
    FX --> D
    D --> L[drift/layout.rs<br/>generated from the IDL]
```

- **Prices are keyed by oracle, not by market.** SOL-PERP and SOL spot read the same oracle, so a shock to
  "SOL" moves collateral and the position together, as it does on-chain.
- **Markets are fetched in two `getProgramAccounts` calls** (filtered by size and discriminator) and cached
  for 15 seconds. A wallet's sub-accounts are found with a `memcmp` on the authority field.
- **Fixed-point everywhere.** Inputs such as `"price": "120.5"` are parsed into Drift precisions without going
  through floats, and outputs are rendered exactly from integers.

## Accuracy and limits

These are stated up front so an agent can't overclaim:

- Prices are the **last oracle price Drift cached on each market account**. That is what the program uses
  as a fallback, but it can lag the live Pyth/Switchboard feed by seconds. Stale prices are flagged.
- **Maintenance margin, and so liquidation, is exact.** Initial margin omits one haircut: Drift's
  `unrealized_pnl_max_imbalance` cap on positive PnL, which needs AMM reserve math. It can only make the
  real initial margin stricter, and every report carries that warning.
- The quote asset (USDC) is valued at $1, and the strict TWAP clamp Drift applies to some *initial* checks is
  not modelled.
- `simulate` fills at the given or oracle price, with no slippage or AMM impact.
- Drift v2 only, for now. The `Source` / `risk` split is there so other Solana perps venues can be added.

## Development

```bash
cargo test                      # unit + golden + mainnet-fixture + MCP wire tests
cargo clippy --all-targets -- -D warnings
python3 tools/mock_rpc.py tests/fixtures/swift 8899 &    # local JSON-RPC serving the dumps
cargo run -- --rpc http://127.0.0.1:8899 account 7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc

# after a Drift upgrade
git clone --depth 1 https://github.com/drift-labs/protocol-v2 /tmp/drift
python3 tools/gen_layout.py /tmp/drift/sdk/src/idl/drift.json > src/drift/layout.rs && git diff
```

## License

MIT. The account fixtures and the ported formulas come from
[drift-labs/protocol-v2](https://github.com/drift-labs/protocol-v2) (Apache-2.0); see
`tests/fixtures/README.md`. This is not financial advice, and the tool never moves funds.
