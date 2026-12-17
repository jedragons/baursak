//! Dropping a task future must stop the shell and its descendants. Reap
//! cancelled commands before the next invocation can overwrite their outputs.
use std::{
    io,
    process::ExitStatus,
    sync::{Arc, Mutex},
};

use process_wrap::tokio::{ChildWrapper, CommandWrap};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::SESSION;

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
    process: Option<Process>,
    cleanup: Option<Cleanup>,
}

pub fn spawn(command: Command) -> io::Result<Child> {
    let cleanup = SESSION.try_with(|s| s.borrow().children.clone()).ok();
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
        process: Some(process),
        cleanup,
    })
}

impl Child {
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
