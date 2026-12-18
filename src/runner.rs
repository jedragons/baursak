use std::{env, io, num::NonZeroUsize, path::PathBuf};

use tokio::sync::Mutex;

use crate::{
    Cli, RunOptions,
    cli::{self, Subcommand},
    errors::BaursakError,
    task::TaskAction,
    watch::process,
    workspace::{self, Workspace},
};

/// A failure during project discovery, Lua evaluation or task execution.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(#[from] BaursakError);

/// A public task in declaration order. Private tasks are omitted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TaskInfo {
    /// Task name accepted by [`Runner::run`].
    pub name: String,
    /// Alternative names for the same task.
    pub aliases: Vec<String>,
    /// Description shown by `bk --list`, if any.
    pub description: Option<String>,
}

pub(crate) fn task_info(workspace: &Workspace) -> Vec<TaskInfo> {
    workspace
        .file
        .tasks
        .public_tasks()
        .into_iter()
        .map(|task| {
            let description = task.description.clone().or_else(|| match &task.run {
                TaskAction::Alias(target) => Some(format!("alias for {target}")),
                _ => None,
            });
            TaskInfo {
                name: task.name.clone(),
                aliases: task.aliases.clone(),
                description,
            }
        })
        .collect()
}

/// Reusable settings for running trusted taskfiles on a Tokio runtime.
///
/// Each operation loads a fresh Lua VM. See the [crate documentation](crate)
/// for working directory, output and native module behavior.
#[derive(Debug, Clone)]
pub struct Runner {
    directory: PathBuf,
    file: Option<PathBuf>,
    binary: Option<PathBuf>,
    options: RunOptions,
}

impl Runner {
    /// Start taskfile discovery in this directory. Relative paths are resolved
    /// when the operation acquires the working directory lock.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            file: None,
            binary: None,
            options: RunOptions::default(),
        }
    }

    /// Select a taskfile relative to the discovery directory, as with `bk -f`.
    pub fn taskfile(mut self, file: impl Into<PathBuf>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Bypass and refresh cached tasks, including dependencies.
    pub fn rerun(mut self, rerun: bool) -> Self {
        self.options.rerun = rerun;
        self
    }

    /// Use a matching `bk` executable for workspace globs and cross-project
    /// dependencies. Relative paths are resolved against the host directory.
    /// Without this setting those operations return an error. Local tasks
    /// and exact qualified targets run in-process without a separate binary.
    pub fn workspace_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = Some(binary.into());
        self
    }

    /// List public tasks from the nearest taskfile. Like `bk --list`, this
    /// evaluates top-level Lua and checks the native build task.
    pub async fn tasks(&self) -> Result<Vec<TaskInfo>, Error> {
        let mut cli = self.invocation(None, &[]);
        cli.subcommand.list = true;
        self.execute(cli, async |cli| {
            let workspace = Workspace::load(cli, false).await?;
            Ok(task_info(&workspace))
        })
        .await
    }

    /// Run a public task with literal positional arguments, including values
    /// starting with a dash. No command-line parser runs.
    pub async fn run(&self, task: &str, args: &[&str]) -> Result<(), Error> {
        self.execute(self.invocation(Some(task), args), cli::execute)
            .await
    }

    /// Run the first public task with the supplied positional arguments.
    pub async fn run_default(&self, args: &[&str]) -> Result<(), Error> {
        self.execute(self.invocation(None, args), cli::execute)
            .await
    }

    fn invocation(&self, task: Option<&str>, args: &[&str]) -> Cli {
        Cli {
            directory: self.directory.clone(),
            file: self.file.clone(),
            task: task.map(str::to_owned),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            options: self.options,
            jobs: NonZeroUsize::new(4).unwrap(),
            watch: false,
            all: false,
            exact: false,
            workspace_request: None,
            subcommand: Subcommand::default(),
        }
    }

    async fn execute<T>(
        &self,
        mut cli: Cli,
        action: impl AsyncFnOnce(&Cli) -> Result<T, BaursakError>,
    ) -> Result<T, Error> {
        // The lock must outlive the guard even on cancellation or unwind.
        static DIRECTORY: Mutex<()> = Mutex::const_new(());
        let _lock = DIRECTORY.lock().await;
        let original = env::current_dir().map_err(|e| BaursakError::io(e, "current directory"))?;
        let binary = self.binary.as_ref().map(|path| original.join(path));
        let mut restore = RestoreDirectory(Some(original));

        let result = async {
            cli::prepare(&mut cli)?;
            let cleanup = process::Cleanup::default();
            let operation = process::managed(workspace::enter(cli, action));
            let result = process::CLEANUP
                .scope(cleanup.clone(), EMBEDDED.scope(binary, Box::pin(operation)))
                .await;
            cleanup
                .wait()
                .await
                .map_err(|e| BaursakError::io(e, "reaping children"))?;
            result
        }
        .await;

        restore
            .restore()
            .map_err(|e| BaursakError::io(e, "restoring working directory"))?;
        Ok(result?)
    }
}

struct RestoreDirectory(Option<PathBuf>);

impl RestoreDirectory {
    fn restore(&mut self) -> io::Result<()> {
        if let Some(path) = self.0.take() {
            env::set_current_dir(path)?;
        }
        Ok(())
    }
}

impl Drop for RestoreDirectory {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

tokio::task_local! {
    static EMBEDDED: Option<PathBuf>;
}

pub(crate) fn workspace_binary() -> io::Result<PathBuf> {
    match EMBEDDED.try_with(Clone::clone) {
        Err(_) => env::current_exe(),
        Ok(Some(path)) => Ok(path),
        Ok(None) => Err(io::Error::other(
            "cross-project tasks require Runner::workspace_binary",
        )),
    }
}

pub(crate) fn protect_host(lua: &mlua::Lua) -> mlua::Result<()> {
    if EMBEDDED.try_with(|_| ()).is_ok() {
        let os: mlua::Table = lua.globals().get("os")?;
        os.set(
            "exit",
            lua.create_function(|_, _: mlua::MultiValue| -> mlua::Result<()> {
                Err(mlua::Error::runtime(
                    "os.exit is disabled in embedded tasks",
                ))
            })?,
        )?;
    }
    Ok(())
}
