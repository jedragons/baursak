use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::fs;

use crate::{
    RunOptions,
    errors::{RunError, WorkspaceError},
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
    pub taskfiles: Vec<Arc<Taskfile>>,
}

impl Workspace {
    pub async fn load(file: Option<&Path>, options: RunOptions) -> Result<Self, WorkspaceError> {
        let locations = discover_taskfiles(file).await?;
        let mut taskfiles = Vec::with_capacity(locations.len());

        for (i, location) in locations.iter().enumerate() {
            let package_path = build_package_path(location, &locations[i..]).await;
            let taskfile = Taskfile::load(
                location.file.clone(),
                location.directory.clone(),
                &package_path,
                options,
            )
            .await?;
            taskfiles.push(taskfile);
        }

        Ok(Self { taskfiles })
    }

    pub async fn read_current_file(file: Option<&Path>) -> Result<String, WorkspaceError> {
        let path = match file {
            Some(file) => resolve_specified_file(file).await?.file,
            None => {
                discover_taskfiles(None)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or(WorkspaceError::NoTaskFileFound)?
                    .file
            }
        };

        fs::read_to_string(&path)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, path))
    }

    pub(crate) fn find_task(
        &self,
        name: Option<&str>,
    ) -> Result<(&Arc<Taskfile>, Arc<Task>), RunError> {
        let Some(name) = name else {
            let file = self.taskfiles.first().ok_or(RunError::NoTasksDefined)?;
            let task = file.tasks.first_public().ok_or(RunError::NoTasksDefined)?;
            return Ok((file, task));
        };

        // A private task doesn't hide a public task from a parent taskfile.
        let mut found_private = false;
        for file in &self.taskfiles {
            if let Some(task) = file.tasks.get(name) {
                if !task.private {
                    return Ok((file, task));
                }
                found_private = true;
            }
        }

        let task = name.to_owned();
        if found_private {
            Err(RunError::TaskIsPrivate { task })
        } else {
            Err(RunError::TaskNotFound { task })
        }
    }

    pub async fn run(&self, name: Option<&str>, args: &[String]) -> Result<(), RunError> {
        let (file, task) = self.find_task(name)?;
        let target = task.name.clone();
        task.execute(file, TaskArgs::from_cli(args), target).await?;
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

    let directory = file
        .parent()
        .expect("file should always have parent")
        .to_owned();

    Ok(TaskfileLocation { file, directory })
}

async fn discover_taskfiles(file: Option<&Path>) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    let mut locations = Vec::new();
    let start_dir = match file {
        Some(file) => {
            let initial = resolve_specified_file(file).await?;
            let dir = initial.directory.clone();
            locations.push(initial);
            dir
        }
        None => env::current_dir().map_err(WorkspaceError::GetCurrentDir)?,
    };

    for dir in start_dir.ancestors() {
        for candidate in BAURSAK_FILES {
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

    if locations.is_empty() {
        return Err(WorkspaceError::NoTaskFileFound);
    }

    Ok(locations)
}

async fn build_package_path(
    location: &TaskfileLocation,
    ancestor_locations: &[TaskfileLocation],
) -> String {
    let mut dirs = Vec::new();
    let mut add = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(parent) = location.file.parent()
        && BAURSAK_DIRS
            .iter()
            .any(|name| location.directory.join(name) == parent)
    {
        add(parent.to_owned());
    }

    for dir in location.directory.ancestors() {
        for name in BAURSAK_DIRS {
            let candidate = dir.join(name);
            // Creating the cache must not change Lua's package.path on the next run.
            if (dir == location.directory && *name == ".baursak")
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
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(";")
}
