mod config;
mod paths;
pub mod process;
mod reload;

pub use config::Config;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::{sync::mpsc, time::sleep};

use crate::{
    Cli,
    errors::{BaursakError, RunError},
    task::{LiveRoot, Task, TaskArgs, resolve_alias},
    taskfile::{LuaLock, Taskfile},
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
    lua_locks: HashMap<PathBuf, LuaLock>,
    events: mpsc::Sender<()>,
    root: Option<String>,
    force_restart: bool,
    forced: HashSet<String>,
    errors: mpsc::Sender<io::Error>,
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

// Both VMs belong to this process. A cached Lua child waiting for reload
// messages must not hold the next build out of the directory-wide lock.
pub fn lua_lock(directory: &Path) -> LuaLock {
    SESSION
        .try_with(|session| {
            session
                .borrow_mut()
                .lua_locks
                .entry(directory.to_owned())
                .or_default()
                .clone()
        })
        .unwrap_or_default()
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

pub fn outputs(name: &str, files: &crate::cache::files::Files) {
    let _ = SESSION.try_with(|session| session.borrow_mut().paths.outputs(name, files));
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

async fn execute(cli: &Cli, initial: bool) -> Result<Option<Arc<LiveRoot>>, BaursakError> {
    let workspace = Workspace::load(cli.file.as_deref(), cli.options).await?;
    let (file, task) = workspace.find_task(cli.task.as_deref())?;
    let task = resolve_alias(task, &file.tasks)?;
    if task.watch.on_reload.is_some() {
        let root = LiveRoot::prepare(file, task, TaskArgs::from_cli(&cli.args)).await?;
        return Ok(Some(Arc::new(root)));
    }

    if initial {
        workspace.run(cli.task.as_deref(), &cli.args).await?;
    }
    Ok(None)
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
    let execution = execute(cli, true);
    let mut change = Box::pin(next_change(&mut events));
    tokio::pin!(execution);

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
        Ok(Some(root)) => {
            drop(change);
            // The first debounce may already have consumed an event.
            SESSION.with(|s| {
                let _ = s.borrow().events.try_send(());
            });
            return reload::run(cli, root, events).await;
        }
        Ok(None) => {}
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

        let session = Session {
            paths: Paths::new(tx.clone()).map_err(watch_error)?,
            lua_locks: HashMap::new(),
            events: tx,
            root: None,
            force_restart: true,
            forced,
            errors,
        };

        let next = tokio::select! {
            biased;
            signal = tokio::signal::ctrl_c() => signal.map(|_| None),
            Some(error) = failures.recv() => Err(error),
            result = SESSION.scope(RefCell::new(session), run_once(cli, rx)) => result.map(Some),
        };

        process::reap().await.map_err(watch_error)?;
        let Some(changes) = next.map_err(watch_error)? else {
            return Ok(());
        };
        forced = changes;
    }
}
