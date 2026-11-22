# vendor/

`alacritty_terminal/` — crate `alacritty_terminal` 0.26.0 with rustam's read accessors and three fixes taken from
upstream, plus `Config::xtversion` and the `Handler::report_version` implementation (XTVERSION). What differs from
the published crate and how to update it: `alacritty_terminal/PATCH.md`.

`vte/` — crate `vte` 0.15.0 with one new `Handler` method, `report_version`, dispatched for `CSI > q` / `CSI > 0 q`,
so the parser (not a second scanner) answers XTVERSION in the order of the requests. What differs and how to check
it: `vte/PATCH.md`.
