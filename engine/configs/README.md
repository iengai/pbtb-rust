# Example strategy configs

These files are format examples and test fixtures, not tuned settings; tuned
or copied values never go in the repo (they live in runtime config). Some
values are kept because tests pin them (sizes that round to a minimum, leg
counts, symbol names).

| File | Shape |
|---|---|
| `example_short_ladder.json` | Short the top-scored coins after a pullback from the 24h high; fixed-multiple adds, the first three from the average price and later ones from the last fill; one take-profit on the average. |
| `example_short_scan.json` | Short coins up more than a threshold over 24h at weighted session hours; scan-mode adds with a cost cap. |
| `example_long_grid.json` | Long grid on three symbols: reopen at the 1m close after each take-profit (one symbol waits for a pullback under its high since the last close), evenly spaced adds from the first fill, per-symbol overrides. |
