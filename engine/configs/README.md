# Strategy configs

Specs and their sources: the "跟单策略规格与自研引擎方案" doc
(https://claude.ai/artifact/Ug5xepdsB4i2PwRzajXgrb). Observed values come from
`strategy_lab/research/bybit_copytrade/leaders/<nick>/` on the lab machine.

| File | Strategy |
|---|---|
| `passive_income.json` | Short pumped coins after a 5% pullback from the 24h high; fixed-multiple DCA; 3.9% take-profit. Risk caps are ours, not the leader's. |
| `top_trading.json` | Top_Trading's long grid on DOGE/ONDO/HYPE as of 2026-12-16: reopen at the 1m close after each take-profit (HYPE: when price touches 1% below the high since its last close, at that level), evenly spaced adds from the first fill (1.316%, ONDO 1.03%) at x1.42 quantity, take-profit +1.09% on the average (HYPE 2%). No stop, no caps: his own rules, for fill-by-fill paper comparison. Source: `leaders/Top_Trading/SUMMARY_20261216.md` in project files. |
