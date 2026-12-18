//! Keep the running root and the next launch definition separate. A failed
//! build must change neither the live process nor its output baseline.
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{Arc, Mutex},
};

use mlua::{Error, Value};
use tokio::sync::mpsc;

use super::{DEBOUNCE, Paths, SESSION, execute, next_change, process};
use crate::{
    Cli,
    cache::{self, ACTIVE, Scope, files::Files},
    dotenv,
    errors::{BaursakError, RunError, WorkspaceError},
    task::{
        self, LiveRoot,
        handle::{self, Handle},
    },
};

#[derive(Default)]
struct Outputs {
    files: HashMap<String, Files>,
    executed: HashSet<String>,
}

impl Outputs {
    async fn read() -> io::Result<Self> {
        let dependencies =
            SESSION.with(|s| s.borrow().paths.dependency_outputs().collect::<Vec<_>>());
        tokio::task::spawn_blocking(move || {
            let mut outputs = Self::default();
            for (name, cwd, files, executed) in dependencies {
                if let Some(mut files) = files {
                    if !files.has_digests() {
                        // An incomplete trace may have prevented a cache save.
                        files.hash_all(&cwd, cache::Mode::Content, None)?;
                    }
                    outputs.files.insert(name, files);
                } else if executed {
                    outputs.executed.insert(name);
                }
            }
            Ok(outputs)
        })
        .await?
    }

    fn changes(&self, previous: &Self) -> HashMap<String, bool> {
        let mut changed = HashMap::new();
        for (name, files) in &self.files {
            if !previous
                .files
                .get(name)
                .is_some_and(|old| files.same_contents(old))
            {
                changed.insert(name.clone(), true);
            }
        }
        for name in &self.executed {
            changed.insert(name.clone(), true);
        }
        changed
    }
}

async fn callback(
    root: &LiveRoot,
    handle: Handle,
    changed: HashMap<String, bool>,
) -> mlua::Result<()> {
    let callback = root.task.watch.on_reload.as_ref().unwrap();
    let action = handle::scope(None, callback.call_async::<()>((handle, changed)));
    let action = dotenv::CURRENT.scope(root.env.clone(), action);
    let action = task::CURRENT.scope(root.task.clone(), action);
    ACTIVE.scope(Scope::for_task(&root.task), action).await
}

pub(super) async fn run(
    cli: &Cli,
    root: Arc<LiveRoot>,
    mut events: mpsc::Receiver<()>,
) -> io::Result<HashSet<String>> {
    let mut previous = Outputs::read().await?;
    let latest = Arc::new(Mutex::new(root));

    handle::scope(None, async {
        let launch = latest.clone();
        let handle = handle::start(true, move |inbox| {
            let root = launch.lock().unwrap().clone();
            Box::pin(async move {
                root.run(inbox).await.map_err(Error::external)?;
                Ok(Value::Nil)
            })
        });

        loop {
            let change = next_change(&mut events);
            tokio::pin!(change);
            let changes = tokio::select! {
                biased;
                result = handle.wait() => {
                    if let Err(error) = result {
                        if let Some(RunError::Restart(code)) = error.downcast_ref::<RunError>() {
                            eprintln!("Restart requested (exit code {code})");
                            tokio::time::sleep(DEBOUNCE).await;
                            return Ok(HashSet::new());
                        }
                        eprintln!("error: {error}");
                    }
                    eprintln!("Watching for changes...");
                    return Ok(change.await?.force);
                }
                changes = &mut change => changes?,
            };

            SESSION.with(|session| -> io::Result<()> {
                let mut session = session.borrow_mut();
                session.paths = Paths::new(session.events.clone())?;
                session.forced = changes.force;
                Ok(())
            })?;

            let next = match execute(cli, false).await {
                Ok(Some(root)) => root,
                // Stop the live VM before discovery needs to change process cwd.
                Ok(None) | Err(BaursakError::Workspace(WorkspaceError::LiveDirectoryChange)) => {
                    handle.stop().await?;
                    return Ok(HashSet::new());
                }
                Err(error) => {
                    eprintln!("{error}");
                    process::reap().await?;
                    continue;
                }
            };

            let outputs = match Outputs::read().await {
                Ok(outputs) => outputs,
                Err(error) => {
                    eprintln!("error reading dependency outputs: {error}");
                    continue;
                }
            };
            let changed = outputs.changes(&previous);
            let restart = latest.lock().unwrap().differs(&next);
            *latest.lock().unwrap() = next.clone();

            if !handle.running() {
                // A change was already consumed while this run was exiting.
                let _ = handle.wait().await;
                return Ok(HashSet::new());
            }
            if restart {
                handle.restart().await?;
            }

            match callback(&next, handle.clone(), changed).await {
                Ok(()) => previous = outputs,
                Err(error) => eprintln!("error in on_reload: {error}"),
            }
        }
    })
    .await
    .map_err(|error| io::Error::other(error.to_string()))
}
