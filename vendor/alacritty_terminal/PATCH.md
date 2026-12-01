# vendor/alacritty_terminal — what differs from the published 0.26.0

Source: crate `alacritty_terminal` 0.26.0, copied from `~/.cargo/registry/src/*/alacritty_terminal-0.26.0/`.
Wired in by the root `Cargo.toml`:

```toml
[patch.crates-io]
alacritty_terminal = { path = "vendor/alacritty_terminal" }
```

Check the list below against the copy at any time:
`diff -r ~/.cargo/registry/src/*/alacritty_terminal-0.26.0 vendor/alacritty_terminal`
(expected: `Cargo.toml`, `Cargo.toml.orig`, `PATCH.md`, `src/grid/row.rs`, `src/term/cell.rs`, `src/term/mod.rs`).

## 1. Read access to private state (rustam's own addition)

Why: the snapshot of a session (`crates/rustam-session/src/snapshot.rs`) must read state that the core keeps in
private fields. Keeping a second copy of that state next to the core would create a second owner of it.

In `src/term/mod.rs`, right after `Term::mode()`:

```rust
    // ---- rustam additions: read-only access to private state (see vendor/PATCH.md) ----

    /// Keyboard mode stacks: (active screen, inactive screen).
    pub fn keyboard_mode_stacks(&self) -> (&[KeyboardModes], &[KeyboardModes]) {
        (&self.keyboard_mode_stack, &self.inactive_keyboard_mode_stack)
    }

    /// The grid of the screen that is not currently shown.
    pub fn inactive_grid(&self) -> &Grid<Cell> {
        &self.inactive_grid
    }

    /// Scrolling region, indexed from the top of the viewport.
    pub fn scroll_region(&self) -> &Range<Line> {
        &self.scroll_region
    }

    /// One flag per column: `true` where a tab stop is set.
    pub fn tab_stops(&self) -> &[bool] {
        &self.tabs.tabs
    }

    /// Window title as set by the program, if any.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Titles saved by `CSI 22 t`, oldest first (`None` is the unset title).
    pub fn title_stack(&self) -> &[Option<String>] {
        &self.title_stack
    }

    /// Character set (G0..G3) that ASCII is currently mapped through.
    pub fn active_charset(&self) -> CharsetIndex {
        self.active_charset
    }
```

## 1a. XTVERSION (rustam's own addition; needs the patched `vendor/vte`, see `../vte/PATCH.md`)

Why: the answer to `CSI > q` / `CSI > 0 q` must come from the parser's own dispatch, so it keeps the order of the
requests (also inside a synchronized block). The creator of the `Term` names the terminal; `None` does not answer.

In `src/term/mod.rs`:
- `Config` gets `pub xtversion: Option<String>` (default `None`);
- `impl Handler for Term`: `fn report_version` sends `Event::PtyWrite("ESC P > | <xtversion> ESC \")` when the field is
  set, next to `identify_terminal`.

The expected `diff -r` list above is unchanged (`src/term/mod.rs` was already in it).

## 1b. ECH over half a wide character (rustam's own fix)

Why: `CSI n X` (erase characters) whose range starts on the spacer of a wide character, or ends on its left half,
cleared only that half: the other half stayed as a spacer without its character (or a character without its
spacer). VTE (the old hub's terminal) and xterm erase the whole character; `write_at_cursor` here already removes the
other half when a character is written over one half.

In `src/term/mod.rs` `Handler::erase_chars`: the range grows by one cell at either edge that cuts a wide character,
and a leading spacer at the end of the row above is removed when the wide character at column 0 goes (as in
`write_at_cursor`). Test: `crates/rustam-term/tests/vendor_limits.rs` (`ech_*`).

## 1c. A mark beside the selection (rustam's own addition)

Why: a click on a message in the window's Chat panel marks the lines where Claude Code drew it. Made a selection, the
mark was copied by Ctrl+C in place of the interrupt and took the owner's own selection. The lines move with output,
so only the core, which moves the selection, can keep a mark on them; a second owner would have to guess the scroll.

In `src/term/mod.rs`: `Term` has `pub mark: Option<Selection>` next to `selection`, and every place that rotates,
filters or drops `selection` (resize, the alternate screen swap, `scroll_up_relative`/`scroll_down_relative`,
`clear_line`, `clear_screen` Above/Below/All/Saved, `reset_state`) does the same to `mark`. Nothing copies it.
Test: `crates/rustam-term` `a_mark_is_not_a_selection_and_moves_with_its_lines`.

## 2. Fixes taken from upstream alacritty (released after 0.26.0), text as upstream

| Fix | Upstream | Files here |
|---|---|---|
| Kitty keyboard mode stack: at the 4096 limit the bottom was removed from the *title* stack (`title_stack.remove(0)`): a panic on an empty title stack, otherwise unbounded growth. Now `keyboard_mode_stack.remove(0)`. | commit `542147067dd016fc5f49120ef0ba605a98a4e3a7` "Fix Kitty keyboard mode stack size limit", PR #9073, closes issue #9071 (same bug as issue #8957) | `src/term/mod.rs` `push_keyboard_mode` |
| Zero-width characters per cell were unbounded (`Vec<char>`). Now `ArrayVec<char, MAX_ZEROWIDTH_CHARS>` with `MAX_ZEROWIDTH_CHARS = 9`; `push_zerowidth` drops the extra ones (`try_push`). Adds the dependency `arrayvec = { version = "0.7.2", features = ["serde"] }`. | commit `ede2ac144da4dec4c075bfa803aacf3b3739bce6` "Fix unbounded zerowidth character limit", PR #9035 | `src/term/cell.rs`, `Cargo.toml`, `Cargo.toml.orig` |
| `Row::new(0)` wrote a cell into a `Vec` of zero capacity (only a `debug_assert!` guarded it): undefined behaviour in a release build. Now `iter::repeat_with(T::default).take(columns).collect()`. | commit `d692748d3f61253ebe9f5094320120d22f6a046f` "Fix unsoundness in `Row::new` when `columns == 0`", PR #9036 | `src/grid/row.rs` |

Not part of the copy: a grid smaller than `MIN_COLUMNS` × `MIN_SCREEN_LINES` still panics inside the core (as
upstream: alacritty's `SizeInfo` clamps the size before handing it over). The owner of the size clamps:
`rustam-term` `TermCore::grid_size`. Tests: `crates/rustam-term/tests/vendor_limits.rs`.

## Updating the version

1. Copy the new version into a fresh path: `cp -r ~/.cargo/registry/src/*/alacritty_terminal-<new>/ <path>`, then
   swap it in as `vendor/alacritty_terminal`; keep `[workspace.dependencies] alacritty_terminal` in step.
2. Insert the block of section 1 after `Term::mode()` in `src/term/mod.rs` (if a field was renamed, adapt the
   one-line bodies). Drop each fix of section 2 that the new version already contains.
3. `cargo test -p rustam-session -p rustam-term` — the `snapshot_tests` equality checks fail loudly if the core
   changed what a snapshot must carry; `vendor_limits` checks the limits above.
