mod config;
mod paths;
pub mod process;

pub use config::Config;

use std::{cell::RefCell, collections::HashSet, io, path::Path, time::Duration};

use tokio::{sync::mpsc, time::sleep};

use crate::{
    Cli,
    errors::{BaursakError, RunError},
    task::Task,
    taskfile::Taskfile,
    workspace::Workspace,
};
use paths::Paths;

const DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Default)]
struct Changes {
    pending: bool,
    force: HashSet<String>,
}

// Each invocation owns a fresh workspace and watch list. Calls from Lua and
// parallel dependencies share this scope, just like the normal task runner.
struct Session {
    paths: Paths,
    root: Option<String>,
    force_restart: bool,
    forced: HashSet<String>,
    errors: mpsc::Sender<io::Error>,
    children: process::Cleanup,
}

tokio::task_local! {
    static SESSION: RefCell<Session>;
}

pub fn active() -> bool {
    SESSION.try_with(|_| ()).is_ok()
}

fn register(f: impl FnOnce(&mut Session) -> io::Result<()>) {
    let _ = SESSION.try_with(|session| {
        let mut session = session.borrow_mut();
        if let Err(error) = f(&mut session) {
            let _ = session.errors.try_send(error);
        }
    });
}

pub fn file(path: &Path) {
    register(|session| session.paths.file(path));
}

pub fn task(file: &Taskfile, task: &Task, parents: &[String]) {
    register(|session| {
        if parents.is_empty() {
            session.root = Some(task.name.clone());
            session.force_restart = task.watch.force_restart;
        }
        if let Some((path, _)) = task.dotenv.path(file) {
            session.paths.file(&path)?;
        }
        session.paths.task(task, parents)
    });
}

pub fn forced(name: &str) -> bool {
    SESSION
        .try_with(|s| s.borrow().forced.contains(name))
        .unwrap_or(false)
}

pub fn restart_on_exit(task: &Task, code: i32) -> bool {
    task.watch.restart_on_exit.matches(code)
        && SESSION
            .try_with(|s| s.borrow().root.as_ref() == Some(&task.name))
            .unwrap_or(false)
}

pub struct Writing<'a>(&'a str);

pub fn writing(name: &str) -> Writing<'_> {
    let _ = SESSION.try_with(|s| s.borrow_mut().paths.start_write(name));
    Writing(name)
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        register(|s| s.paths.finish_write(self.0));
    }
}

async fn execute(cli: &Cli) -> Result<(), BaursakError> {
    let workspace = match &cli.file {
        Some(file) => Workspace::load_from_file(file, cli.rerun).await?,
        None => Workspace::load(cli.rerun).await?,
    };
    workspace.run(cli.task.as_deref(), &cli.args).await?;
    Ok(())
}

async fn next_change(events: &mut mpsc::Receiver<()>) -> io::Result<Changes> {
    loop {
        events.recv().await;
        // Wait for a quiet interval, bounded so continuous writes cannot starve the task.
        for _ in 0..5 {
            if tokio::time::timeout(DEBOUNCE, events.recv()).await.is_err() {
                break;
            }
        }
        let changes = SESSION.with(|s| s.borrow_mut().paths.changes())?;
        if changes.pending {
            return Ok(changes);
        }
    }
}

async fn run_once(cli: &Cli, mut events: mpsc::Receiver<()>) -> io::Result<HashSet<String>> {
    let execution = execute(cli);
    let change = next_change(&mut events);
    tokio::pin!(execution, change);

    // Keep the same change future across task completion: an event can
    // arrive just before exit and still be in its debounce window.
    let mut queued = Changes::default();
    let result = tokio::select! {
        result = &mut execution => result,
        changes = &mut change => {
            queued = changes?;
            if SESSION.with(|s| s.borrow().force_restart) {
                return Ok(queued.force);
            }
            execution.await
        }
    };

    match result {
        Err(BaursakError::Run(RunError::Restart(code))) => {
            eprintln!("Restart requested (exit code {code})");
            queued
                .force
                .extend(SESSION.with(|s| s.borrow().root.clone()));
            sleep(DEBOUNCE).await;
            queued.pending = true;
        }
        Err(error) => {
            if SESSION.with(|s| s.borrow().root.is_none())
                && !matches!(
                    error,
                    BaursakError::Workspace(crate::errors::WorkspaceError::ExecutingScript(_))
                )
            {
                return Err(io::Error::other(error.to_string()));
            }
            eprintln!("{error}");
        }
        Ok(()) => {}
    }
    if queued.pending {
        // Include edits made while waiting for the previous command to exit.
        queued
            .force
            .extend(SESSION.with(|s| s.borrow_mut().paths.changes())?.force);
        return Ok(queued.force);
    }
    eprintln!("Watching for changes...");
    Ok(change.await?.force)
}

pub async fn run(cli: &Cli) -> Result<(), BaursakError> {
    let watch_error = |error| BaursakError::io(error, "watch");
    let mut forced = HashSet::new();
    loop {
        let (tx, rx) = mpsc::channel(1);
        let (errors, mut failures) = mpsc::channel(1);
        let cleanup = process::Cleanup::default();
        let session = Session {
            paths: Paths::new(tx).map_err(watch_error)?,
            root: None,
            force_restart: true,
            forced,
            errors,
            children: cleanup.clone(),
        };
        let next = tokio::select! {
            biased;
            signal = tokio::signal::ctrl_c() => signal.map(|_| None),
            Some(error) = failures.recv() => Err(error),
            result = SESSION.scope(RefCell::new(session), run_once(cli, rx)) => result.map(Some),
        };
        cleanup.wait().await.map_err(watch_error)?;
        let Some(changes) = next.map_err(watch_error)? else {
            return Ok(());
        };
        forced = changes;
    }
}
