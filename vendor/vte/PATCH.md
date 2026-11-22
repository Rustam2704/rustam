# vendor/vte — what differs from the published 0.15.0

Source: crate `vte` 0.15.0, copied from `~/.cargo/registry/src/*/vte-0.15.0/` (without `.cargo-ok` and
`.cargo_vcs_info.json`). Wired in by the root `Cargo.toml`:

```toml
[patch.crates-io]
vte = { path = "vendor/vte" }
```

Check the list below against the copy at any time:
`diff -r ~/.cargo/registry/src/*/vte-0.15.0 vendor/vte`
(expected: `PATCH.md`, `src/ansi.rs`, and the two service files above as "only in the registry").

## XTVERSION is dispatched by the parser

Why: the published `vte::ansi` drops `CSI > q` and `CSI > 0 q`. A reply made outside the parser (a second scanner of
the byte stream) cannot know when the parser holds bytes (synchronized output, `CSI ? 2026 h … l`), so its answer
came before the answers to earlier requests. The parser owns the sequence boundaries and the order of requests.

In `src/ansi.rs`:
- trait `Handler`: new method `fn report_version(&mut self) {}` (empty by default), next to `identify_terminal`;
- `csi_dispatch`: the branch `('q', [b'>'])` with at most one parameter, absent or 0, calls `handler.report_version()`.
  Any other parameter (`CSI > 1 q`, `CSI > 0;1 q`) is not answered, as before.

`vendor/alacritty_terminal` implements the method (see its `PATCH.md`).

## Updating the version

Copy the new version over, re-apply the two changes above, and re-run `cargo test -p rustam-session`
(`replies_inside_a_synchronized_block_come_after_it_in_the_order_of_the_requests`).
