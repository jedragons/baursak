//! Dropping a task future must stop the shell and its descendants. Reap
//! cancelled commands before the next invocation can overwrite their outputs.

use std::{
    io,
    process::ExitStatus,
    sync::{Arc, Mutex},
};

use process_wrap::tokio::{ChildWrapper, CommandWrap};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

use crate::task::handle::{Inbox, forward};

tokio::task_local! {
    pub static CLEANUP: Cleanup;
    static MANAGED: ();
}

pub async fn managed<T>(future: impl Future<Output = T>) -> T {
    MANAGED.scope((), future).await
}

pub async fn reap() -> io::Result<()> {
    CLEANUP.with(Clone::clone).wait().await
}

type Process = Box<dyn ChildWrapper>;

#[derive(Clone, Default)]
pub struct Cleanup(Arc<Mutex<Vec<Process>>>);

impl Cleanup {
    pub async fn wait(self) -> io::Result<()> {
        let cancelled = std::mem::take(&mut *self.0.lock().unwrap());
        for mut child in cancelled {
            child.wait().await?;
        }
        Ok(())
    }
}

pub struct Child {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    process: Option<Process>,
    cleanup: Option<Cleanup>,
}

pub fn spawn(command: Command) -> io::Result<Child> {
    spawn_command(command, false)
}

/// A timeout needs the same tree-wide cancellation as watch mode.
pub fn spawn_command(command: Command, timed: bool) -> io::Result<Child> {
    let cleanup = (timed || super::active() || MANAGED.try_with(|_| ()).is_ok())
        .then(|| CLEANUP.with(Clone::clone));
    let mut command = CommandWrap::from(command);

    if cleanup.is_some() {
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        command.wrap(process_wrap::tokio::JobObject);
    }

    let mut process = command.spawn()?;
    Ok(Child {
        stdin: process.stdin().take(),
        stdout: process.stdout().take(),
        stderr: process.stderr().take(),
        process: Some(process),
        cleanup,
    })
}

impl Child {
    pub async fn wait_with_input(&mut self, inbox: Option<Inbox>) -> io::Result<ExitStatus> {
        if let Some(inbox) = inbox {
            let input = forward(inbox, self.stdin.take().unwrap());
            tokio::select! {
                status = self.wait() => return status,
                () = input => {}
            }
        }
        self.wait().await
    }

    pub async fn terminate(&mut self) -> io::Result<()> {
        // The command can exit between the deadline and the kill request.
        let _ = self.process.as_mut().unwrap().start_kill();
        self.wait().await?;
        Ok(())
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let result = self.process.as_mut().unwrap().wait().await?;
        self.cleanup = None;
        Ok(result)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            let mut process = self.process.take().unwrap();
            let _ = process.start_kill();
            cleanup.0.lock().unwrap().push(process);
        }
    }
}
