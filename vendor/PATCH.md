# vendor/alacritty_terminal

Source: crate `alacritty_terminal` 0.26.0, copied as is from
`~/.cargo/registry/src/*/alacritty_terminal-0.26.0/` (`cp -r <that dir> vendor/alacritty_terminal`).
Wired in by the root `Cargo.toml`:

```toml
[patch.crates-io]
alacritty_terminal = { path = "vendor/alacritty_terminal" }
```

Why: the snapshot of a session (`crates/rustam-session/src/snapshot.rs`) must read state that the core keeps in
private fields. Keeping a second copy of that state next to the core would create a second owner of it.

## What was added (only reads, in `src/term/mod.rs`, right after `Term::mode()`)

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

    /// Character set (G0..G3) that ASCII is currently mapped through.
    pub fn active_charset(&self) -> CharsetIndex {
        self.active_charset
    }
```

Nothing else in the copy differs from the published crate.

## Updating the version

1. Replace the directory with the new version: `cp -r ~/.cargo/registry/src/*/alacritty_terminal-<new>/ vendor/alacritty_terminal`
   (into a fresh path, then swap), keep `[workspace.dependencies] alacritty_terminal` in step.
2. Insert the block above after `Term::mode()` in `src/term/mod.rs` (if a field was renamed, adapt the one-line bodies).
3. `cargo test -p rustam-session` — the `snapshot_tests` equality checks fail loudly if the core changed what a
   snapshot must carry.
