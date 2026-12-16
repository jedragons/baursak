use std::{
    env,
    path::{Path, PathBuf},
};

use tokio::fs;

use crate::{
    errors::{RunError, WorkspaceError},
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
    pub tasktree: Vec<Taskfile>,
}

impl Workspace {
    pub async fn load_from_file(
        file: impl AsRef<Path>,
        rerun: bool,
    ) -> Result<Self, WorkspaceError> {
        let initial = resolve_specified_file(file.as_ref()).await?;
        let locations = discover_taskfiles(initial.directory.clone(), Some(initial)).await?;
        Self::load_from_locations(locations, rerun).await
    }

    pub async fn load(rerun: bool) -> Result<Self, WorkspaceError> {
        let current_dir = env::current_dir().map_err(WorkspaceError::GetCurrentDir)?;
        let locations = discover_taskfiles(current_dir, None).await?;
        Self::load_from_locations(locations, rerun).await
    }

    pub async fn read_current_file(file: Option<&Path>) -> Result<String, WorkspaceError> {
        let path = match file {
            Some(file) => resolve_specified_file(file).await?.file,
            None => {
                let current_dir = env::current_dir().map_err(WorkspaceError::GetCurrentDir)?;
                let locations = discover_taskfiles(current_dir, None).await?;
                locations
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

    async fn load_from_locations(
        locations: Vec<TaskfileLocation>,
        rerun: bool,
    ) -> Result<Self, WorkspaceError> {
        let mut tasktree = Vec::with_capacity(locations.len());
        for (i, location) in locations.iter().enumerate() {
            let package_path = build_package_path(location, &locations[i..]).await;
            let taskfile = Taskfile::load(
                location.file.clone(),
                location.directory.clone(),
                &package_path,
                rerun,
            )
            .await?;
            tasktree.push(taskfile);
        }

        Ok(Self { tasktree })
    }

    pub async fn run(&self, name: Option<&str>, args: &[String]) -> Result<(), RunError> {
        match name {
            None => {
                let taskfile = self.tasktree.first().ok_or(RunError::NoTasksDefined)?;
                let tasks = taskfile.tasks.clone();

                tasks
                    .first_public()
                    .ok_or(RunError::NoTasksDefined)?
                    .run(taskfile.lua.clone(), tasks, args.to_vec())
                    .await
            }

            Some(name) => {
                let mut found_private = false;

                for taskfile in &self.tasktree {
                    let tasks = taskfile.tasks.clone();
                    if let Some(task) = tasks.get(name) {
                        if task.private {
                            found_private = true;
                            continue;
                        }
                        return task.run(taskfile.lua.clone(), tasks, args.to_vec()).await;
                    }
                }

                if found_private {
                    Err(RunError::TaskIsPrivate {
                        task: name.to_owned(),
                    })
                } else {
                    Err(RunError::TaskNotFound {
                        task: name.to_owned(),
                    })
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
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

async fn discover_taskfiles(
    start_dir: PathBuf,
    initial: Option<TaskfileLocation>,
) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    let mut locations: Vec<TaskfileLocation> = initial.into_iter().collect();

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
