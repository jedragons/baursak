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

    async fn load_from_locations(locations: Vec<TaskfileLocation>) -> Result<Self, WorkspaceError> {
        let mut tasktree = Vec::new();
        for location in locations {
            let options = TaskfileLoadOptions {
                path: location.file,
                directory: location.directory,
                package_path: String::new(),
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
                    .first()
                    .ok_or_else(|| RunError::NoTasksDefined)?
                    .run(taskfile.lua.clone(), tasks, args.to_vec())
                    .await?;

                Ok(())
            }

            Some(name) => {
                for taskfile in &self.tasktree {
                    let tasks = taskfile.tasks.clone();
                    if let Some(task) = tasks.get(&TaskId::new(name.to_owned())) {
                        task.run(taskfile.lua.clone(), tasks, args.to_vec()).await?;
                        return Ok(());
                    }
                }

                Err(RunError::TaskNotFound { task: name.into() })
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
