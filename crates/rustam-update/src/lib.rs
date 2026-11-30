//! Installing and updating the program: what is installed, kept in one place with one owner.
//!
//! `layout` owns the folder of installed builds, the two links that name the current and the previous build, the links
//! in the user's bin folder and the copies of the desktop files. Nothing else writes any of them.

pub mod layout;
pub mod handover;
