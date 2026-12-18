//! Run trusted Baursak taskfiles inside a Rust application.
//!
//! Use a Tokio runtime with I/O and time enabled. Each call discovers and
//! evaluates the taskfile afresh, just like a new invocation of `bk`.
//!
//! ```no_run
//! # async fn example() -> Result<(), baursak::Error> {
//! let runner = baursak::Runner::new("./game");
//! for task in runner.tasks().await? {
//!     println!("{}", task.name);
//! }
//! runner.run("build", &["release"]).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Host process
//!
//! Calls are serialized because Lua and native modules use the process working
//! directory. Baursak restores it when the operation finishes or is dropped.
//! Other host threads can observe this change. Use absolute paths in host code
//! or run `bk` separately if the application needs isolation.
//!
//! Taskfiles, including top-level code and native builds, run with the host's
//! privileges. Use trusted projects only. Task output inherits the host streams.
//! The library leaves Ctrl+C handling to the host and turns Lua `os.exit()`
//! into an error. Native modules still have full access to the process and
//! require the host executable to export the Lua 5.5 API.

mod builtins;
mod cache;
mod cli;
mod doctor;
mod dotenv;
mod errors;
mod runner;
mod shell;
mod stdlib;
mod task;
mod taskfile;
mod watch;
mod workspace;

use cli::{Cli, RunOptions};
pub use runner::{Error, Runner, TaskInfo};

#[doc(hidden)]
pub use cli::cli_main;
