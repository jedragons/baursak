use std::{io, path::Path};

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use tokio::process::Command;

pub async fn run_cmd(cmd: &str, cwd: &Path) -> Result<i32, io::Error> {
    let mut command = Command::new("sh");
    command.arg("-c").arg(cmd);
    do_run(command, cwd).await
}

pub async fn run_program(program: &str, args: &[String], cwd: &Path) -> Result<i32, io::Error> {
    let mut command = Command::new(program);
    command.args(args);
    do_run(command, cwd).await
}

async fn do_run(mut command: Command, cwd: &Path) -> Result<i32, io::Error> {
    let result = command.current_dir(cwd).spawn()?.wait().await?;

    #[cfg(unix)]
    if let Some(signal) = result.signal() {
        return Err(io::Error::other(format!(
            "Process terminated by signal {signal}"
        )));
    }

    Ok(result.code().unwrap_or(0))
}
