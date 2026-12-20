mod config;
mod dispatch;
pub(crate) mod output;
pub(crate) use config::address;
pub(crate) use dispatch::{active, bulk, check_dependencies, enter, invoke, shared_action};

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::fs;

use crate::{
    Cli,
    errors::{BaursakError, RunError, WorkspaceError},
    task::{Task, TaskArgs},
    taskfile::Taskfile,
};

const BAURSAK_DIRS: &[&str] = &["baursak", ".baursak"];
const BAURSAK_FILES: &[&str] = &[
    "baursak.lua",
    ".baursak.lua",
    "baursak/tasks.lua",
    ".baursak/tasks.lua",
];

pub struct Workspace {
    pub file: Arc<Taskfile>,
    task: Option<Arc<Task>>,
}

impl Workspace {
    pub async fn load(cli: &Cli, live: bool) -> Result<Self, BaursakError> {
        let locations = discover_taskfiles(cli).await?;
        let mut found_private = false;

        for (i, location) in locations.iter().enumerate() {
            if cli.exact && location.directory != cli.directory {
                break;
            }
            // All tasks in a VM share one root. Finish evaluating each candidate
            // (including its async children) before moving up to the next one.
            if live {
                if !same_file::is_same_file(".", &location.directory)
                    .map_err(WorkspaceError::GetCurrentDir)?
                {
                    return Err(WorkspaceError::LiveDirectoryChange.into());
                }
            } else {
                env::set_current_dir(&location.directory)
                    .map_err(|e| WorkspaceError::EnterDirectory(e, location.directory.clone()))?;
            }

            let package_path = build_package_path(&location.directory, &locations[i..]).await;
            let taskfile = Taskfile::load(
                location.file.clone(),
                location.directory.clone(),
                &package_path,
                cli.options,
                cli.subcommand.doctor,
            )
            .await?;

            let task = match cli.task.as_deref() {
                _ if cli.subcommand.list => None,
                None => taskfile.tasks.first_public(),
                Some(name) => {
                    let Some(task) = taskfile.tasks.get(name) else {
                        continue;
                    };
                    // A private task doesn't hide a public task in a parent.
                    if task.private {
                        found_private = true;
                        continue;
                    }
                    Some(task)
                }
            };

            return Ok(Self {
                file: taskfile,
                task,
            });
        }

        if dispatch::optional() {
            return Err(BaursakError::NoMatch);
        }

        let task = cli.task.clone().expect("only named tasks search ancestors");
        if found_private {
            Err(RunError::TaskIsPrivate { task }.into())
        } else {
            Err(RunError::TaskNotFound { task }.into())
        }
    }

    pub async fn read_current_file(cli: &Cli) -> Result<String, WorkspaceError> {
        let path = discover_taskfiles(cli)
            .await?
            .into_iter()
            .next()
            .ok_or(WorkspaceError::NoTaskFileFound)?
            .file;

        fs::read_to_string(&path)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, path))
    }

    pub fn task(&self) -> Result<Arc<Task>, RunError> {
        self.task.clone().ok_or(RunError::NoTasksDefined)
    }

    pub async fn run(&self, args: &[String]) -> Result<(), RunError> {
        let task = self.task()?;
        let target = task.name.clone();
        task.execute(
            &self.file,
            dispatch::args().unwrap_or_else(|| TaskArgs::from_cli(args)),
            target,
        )
        .await?;
        Ok(())
    }
}

#[derive(PartialEq)]
struct TaskfileLocation {
    file: PathBuf,
    directory: PathBuf,
}

async fn resolve_specified_file(leaf: &Path) -> Result<TaskfileLocation, WorkspaceError> {
    // TODO: every canonicalize error is reported as "does not exist", which hides EACCES/ENOTDIR (wontfix for now)
    let file = fs::canonicalize(leaf)
        .await
        .map_err(|_| WorkspaceError::SpecifiedScriptDoesNotExist(leaf.to_owned()))?;

    if fs::metadata(&file).await.is_ok_and(|m| m.is_dir()) {
        return Err(WorkspaceError::TaskFileIsDir(leaf.to_owned()));
    }

    let parent = file.parent().expect("file should always have parent");
    let directory = if BAURSAK_DIRS.iter().any(|dir| {
        file.ends_with(Path::new(dir).join("tasks.lua"))
            || file.ends_with(Path::new(dir).join("doctor.lua"))
    }) {
        parent.parent().unwrap()
    } else {
        parent
    }
    .to_owned();

    Ok(TaskfileLocation { file, directory })
}

async fn discover_taskfiles(cli: &Cli) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    let mut locations = Vec::new();
    let start_dir = match cli.file.as_deref() {
        Some(file) => {
            let initial = resolve_specified_file(file).await?;
            let dir = initial.directory.clone();
            locations.push(initial);
            dir
        }
        None => cli.directory.clone(),
    };

    // A standalone doctor can run before the ordinary taskfile is loadable.
    let standalone = cli.subcommand.doctor && cli.task.is_none();
    collect_taskfiles(&start_dir, standalone, &mut locations).await;
    if locations.is_empty() {
        return Err(WorkspaceError::NoTaskFileFound);
    }
    Ok(locations)
}

// Definitions stay in the selected directory even if the nearest taskfile
// belongs to a parent. Use normal Lua search paths for build.lua helpers.
pub(crate) async fn prepare_definitions(cli: &Cli) -> Result<String, WorkspaceError> {
    let mut locations = Vec::new();
    collect_taskfiles(&cli.directory, false, &mut locations).await;
    let package_path = build_package_path(&cli.directory, &locations).await;
    let taskfile_dir = locations.first().and_then(|loc| loc.file.parent());
    crate::taskfile::native::prepare(
        taskfile_dir,
        &cli.directory,
        &package_path,
        cli.options,
        false,
    )
    .await
}

async fn collect_taskfiles(
    start_dir: &Path,
    standalone: bool,
    locations: &mut Vec<TaskfileLocation>,
) {
    for dir in start_dir.ancestors() {
        if !dispatch::within(dir) {
            break;
        }
        if !dispatch::included(dir) {
            continue;
        }
        let doctors = ["baursak/doctor.lua", ".baursak/doctor.lua"];
        for candidate in doctors.iter().filter(|_| standalone).chain(BAURSAK_FILES) {
            let file = dir.join(candidate);
            if fs::try_exists(&file).await.unwrap_or(false) {
                let loc = TaskfileLocation {
                    file,
                    directory: dir.to_owned(),
                };
                if locations.last() != Some(&loc) {
                    locations.push(loc);
                }
                break;
            }
        }
    }
}

async fn build_package_path(directory: &Path, ancestor_locations: &[TaskfileLocation]) -> String {
    let mut dirs = Vec::new();
    let mut add = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(parent) = ancestor_locations.first().and_then(|loc| loc.file.parent())
        && BAURSAK_DIRS
            .iter()
            .any(|name| directory.join(name) == parent)
    {
        add(parent.to_owned());
    }

    for dir in directory.ancestors() {
        if !dispatch::within(dir) {
            break;
        }
        for name in BAURSAK_DIRS {
            let candidate = dir.join(name);
            // Creating the cache must not change Lua's package.path on the next run.
            if (dir == directory && *name == ".baursak")
                || fs::metadata(&candidate).await.is_ok_and(|m| m.is_dir())
            {
                add(candidate);
            }
        }

        if ancestor_locations
            .iter()
            .any(|loc| loc.file.parent() == Some(dir))
        {
            add(dir.to_owned());
        }
    }

    dirs.iter()
        .flat_map(|dir| [dir.join("?.lua"), dir.join("?").join("init.lua")])
        .map(crate::taskfile::module_pattern)
        .collect::<Vec<_>>()
        .join(";")
}
