# Strategy configs

Specs and their sources: the "跟单策略规格与自研引擎方案" doc
(https://claude.ai/artifact/Ug5xepdsB4i2PwRzajXgrb). Observed values come from
`strategy_lab/research/bybit_copytrade/leaders/<nick>/` on the lab machine.

| File | Strategy |
|---|---|
| `passive_income.json` | Short pumped coins after a 5% pullback from the 24h high; fixed-multiple DCA; 3.9% take-profit. Risk caps are ours, not the leader's. |
