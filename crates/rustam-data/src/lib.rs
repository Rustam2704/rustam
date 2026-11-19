#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
#[path = "/home/user/ai/claude/claude-hub/app/src/store/mod.rs"]
pub mod store;

pub mod sys {
    pub mod proc;
}

pub mod load;
pub mod trash;
pub mod watch;
pub mod write;
#[cfg(test)]
mod test_dir;
