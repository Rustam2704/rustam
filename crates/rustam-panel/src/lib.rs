//! The owner's panel modules that rustam uses, built here once from the copy in `vendor/sky-panel` (`ORIGIN` there names
//! the panel's commit; before 30.11 they were included from the panel's own tree by an absolute path, so rustam built
//! on one machine only): the
//! window (`rustam`) draws its text with `render`, the terminal cells (`rustam-glyphs`) take the same
//! `render::text::{fc, ft}`. The panel's own tests stay out of rustam's runs (`[lib] test = false` in `Cargo.toml`):
//! they belong to the panel, which runs them from its own tree.
//! The copy is not edited here: what rustam needs that these modules do not have is described, not patched.
#[allow(dead_code, unused_imports)]
#[path = "../../../vendor/sky-panel/src/render"]
pub mod render {
    pub mod text;
}
