pub mod clipboard;
pub mod clock;
pub mod input;
pub mod text_input;
mod present;
mod window;
pub use window::{BeforeWindow, Guard, Leaving, Win, run};

pub mod keys;
