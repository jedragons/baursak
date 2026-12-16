use std::{
    env,
    path::{Path, PathBuf},
};

use lazy_static::lazy_static;
use tokio::fs;

use crate::{
    errors::{RunError, WorkspaceError},
    task::TaskId,
    taskfile::{Taskfile, TaskfileLoadOptions},
};

const BAURSAK_DIRS: &[&str] = &["baursak", ".baursak"];

lazy_static! {
    static ref BAURSAK_FILES: Vec<PathBuf> = vec![
        PathBuf::from("baursak.lua"),
        PathBuf::from(".baursak.lua"),
        PathBuf::from("baursak").join("tasks.lua"),
        PathBuf::from(".baursak").join("tasks.lua"),
    ];
}

pub struct Workspace {
    pub tasktree: Vec<Taskfile>,
}

impl Workspace {
    pub async fn load_from_file(file: impl AsRef<Path>) -> Result<Self, WorkspaceError> {
        let locations = get_all_taskfiles_from_file(file).await?;
        Self::load_from_locations(locations).await
    }

    pub async fn load() -> Result<Self, WorkspaceError> {
        let current_dir = env::current_dir().map_err(WorkspaceError::GetCurrentDir)?;
        let locations = get_all_taskfiles(current_dir).await?;
        Self::load_from_locations(locations).await
    }

    pub async fn read_current_file(file: Option<&Path>) -> Result<String, WorkspaceError> {
        let locations = match file {
            Some(file) => get_all_taskfiles_from_file(file).await?,
            None => {
                let current_dir = env::current_dir().map_err(WorkspaceError::GetCurrentDir)?;
                get_all_taskfiles(current_dir).await?
            }
        };

        let location = locations
            .into_iter()
            .next()
            .ok_or(WorkspaceError::NoTaskFileFound)?;

        fs::read_to_string(&location.file)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, location.file.as_path().into()))
    }

    async fn load_from_locations(locations: Vec<TaskfileLocation>) -> Result<Self, WorkspaceError> {
        let mut tasktree = Vec::new();
        for (i, location) in locations.iter().enumerate() {
            let package_path = build_package_path(location, &locations[i..]).await;
            let options = TaskfileLoadOptions {
                path: location.file.clone(),
                directory: location.directory.clone(),
                package_path,
            };
            let taskfile = Taskfile::load(options).await?;
            tasktree.push(taskfile);
        }

        Ok(Self { tasktree })
    }

    pub async fn run(&self, name: Option<&str>, args: &[String]) -> Result<(), RunError> {
        match name {
            None => {
                let taskfile = self
                    .tasktree
                    .first()
                    .ok_or_else(|| RunError::NoTasksDefined)?;

                let tasks = taskfile.tasks().clone();

                tasks
                    .first_public()
                    .ok_or_else(|| RunError::NoTasksDefined)?
                    .run(taskfile.lua.clone(), tasks, args.to_vec())
                    .await?;

                Ok(())
            }

            Some(name) => {
                let mut found_private = false;
                let id = TaskId::new(name.to_owned());

                for taskfile in &self.tasktree {
                    let tasks = taskfile.tasks.clone();
                    if let Some(task) = tasks.get(&id) {
                        if task.private {
                            found_private = true;
                            continue;
                        }
                        task.run(taskfile.lua.clone(), tasks, args.to_vec()).await?;
                        return Ok(());
                    }
                }

                if found_private {
                    Err(RunError::TaskIsPrivate { task: name.into() })
                } else {
                    Err(RunError::TaskNotFound { task: name.into() })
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

async fn get_all_taskfiles_from_file(
    leaf: impl AsRef<Path>,
) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    let leaf = leaf.as_ref();

    // TODO: every canonicalize error is reported as "does not exist", which hides EACCES/ENOTDIR (wontfix for now)
    // TODO: SpecifiedScriptDoesNotExist shows the path as typed, but TaskFileIsDir shows the canonicalized absolute path
    let file = fs::canonicalize(leaf)
        .await
        .map_err(|_| WorkspaceError::SpecifiedScriptDoesNotExist(leaf.into()))?;

    if fs::metadata(&file).await.is_ok_and(|m| m.is_dir()) {
        return Err(WorkspaceError::TaskFileIsDir(leaf.into()));
    }

    let parent = file
        .parent()
        .expect("file should always have parent")
        .to_owned();

    get_all_taskfiles_starting_in(
        parent.clone(),
        Some(TaskfileLocation {
            file,
            directory: parent,
        }),
    )
    .await
}

async fn get_all_taskfiles(
    leaf: impl AsRef<Path>,
) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    get_all_taskfiles_starting_in(leaf, None).await
}

async fn get_all_taskfiles_starting_in(
    path: impl AsRef<Path>,
    add_to_locations: Option<TaskfileLocation>,
) -> Result<Vec<TaskfileLocation>, WorkspaceError> {
    let mut locations = Vec::new();
    if let Some(file) = add_to_locations {
        locations.push(file);
    }
    walk_dirs_to_root(path.as_ref().to_owned(), &mut locations).await;

    if locations.is_empty() {
        return Err(WorkspaceError::NoTaskFileFound);
    }

    Ok(locations)
}

async fn walk_dirs_to_root(mut current_path: PathBuf, locations: &mut Vec<TaskfileLocation>) {
    loop {
        let mut found = None;
        'files: for p in BAURSAK_FILES.iter() {
            let p = current_path.join(p);
            let loc = TaskfileLocation {
                file: p,
                directory: current_path.clone(),
            };
            if fs::try_exists(&loc.file).await.unwrap_or(false) {
                found = Some(loc);
                break 'files;
            }
        }

        if let Some(found) = found
            && locations.last() != Some(&found)
        {
            locations.push(found);
        }

        match current_path.parent() {
            Some(p) => current_path = p.to_owned(),
            None => break,
        }
    }
}

async fn build_package_path(
    location: &TaskfileLocation,
    ancestor_locations: &[TaskfileLocation],
) -> String {
    let mut dirs = Vec::new();

    if let Some(parent) = location.file.parent()
        && BAURSAK_DIRS
            .iter()
            .any(|name| location.directory.join(name) == parent)
    {
        push_unique(&mut dirs, parent.to_owned());
    }

    let mut current_dir = Some(location.directory.as_path());
    while let Some(dir) = current_dir {
        for name in BAURSAK_DIRS {
            let candidate = dir.join(name);
            if fs::metadata(&candidate).await.is_ok_and(|m| m.is_dir()) {
                push_unique(&mut dirs, candidate);
            }
        }

        if ancestor_locations
            .iter()
            .any(|loc| loc.file.parent() == Some(dir))
        {
            push_unique(&mut dirs, dir.to_owned());
        }

        current_dir = dir.parent();
    }

    format_package_path(&dirs)
}

fn push_unique(dirs: &mut Vec<PathBuf>, dir: PathBuf) {
    if !dirs.contains(&dir) {
        dirs.push(dir);
    }
}

fn format_package_path(dirs: &[PathBuf]) -> String {
    let mut entries = Vec::with_capacity(dirs.len() * 2);
    for dir in dirs {
        entries.push(dir.join("?.lua").to_string_lossy().into_owned());
        entries.push(
            dir.join("?")
                .join("init.lua")
                .to_string_lossy()
                .into_owned(),
        );
    }
    entries.join(";")
}
