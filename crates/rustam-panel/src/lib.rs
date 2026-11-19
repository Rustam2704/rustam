//! The owner's panel modules that rustam uses, included from the panel's tree by path and built here once: the
//! window (`rustam`) draws its frame and text with `render`, the terminal cells (`rustam-glyphs`) take the same
//! `render::text::{fc, ft}`. The panel's own tests stay out of rustam's runs (`[lib] test = false` in `Cargo.toml`):
//! they belong to the panel, which runs them from its own tree.
//! The panel's tree is read only: what rustam needs that these modules do not have is described, not patched here.
#[allow(dead_code, unused_imports)]
#[path = "/home/user/ai/claude/setup/rust/sky-panel/src/render"]
pub mod render {
    pub mod frame;
    pub mod text;
}
