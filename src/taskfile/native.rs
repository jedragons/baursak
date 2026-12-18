use std::{path::Path, sync::Arc};

use mlua::MultiValue;
use tokio::fs;

use super::Taskfile;
use crate::{
    RunOptions,
    errors::WorkspaceError,
    task::{Task, TaskAction, TaskArgs},
};

pub(super) async fn prepare(
    path: &Path,
    directory: &Path,
    package_path: &str,
    options: RunOptions,
    doctor: bool,
) -> Result<String, WorkspaceError> {
    let mut native = [
        directory.join("baursak/native"),
        directory.join(".baursak/native"),
    ];
    if path.parent() == native[1].parent() {
        native.swap(0, 1);
    }

    let cpath = native
        .iter()
        .flat_map(|dir| {
            native_suffixes()
                .iter()
                .map(move |suffix| dir.join(format!("?.{suffix}")))
        })
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(";");

    if doctor {
        return Ok(cpath);
    }

    for dir in native {
        let build = dir.join("build.lua");
        if !fs::try_exists(&build)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, build.clone()))?
        {
            continue;
        }

        // A separate VM gives the build its own cache identity, task map and
        // package.loaded. Its helpers cannot pollute the main task's fingerprint.
        let (file, values) = Taskfile::evaluate(
            build.clone(),
            directory.to_owned(),
            package_path,
            &cpath,
            options,
        )
        .await?;

        let task = build_task(&file, values).map_err(WorkspaceError::ExecutingScript)?;
        let target = task.name.clone();
        Box::pin(Arc::new(task).execute(&file, TaskArgs::default(), target))
            .await
            .map_err(|e| WorkspaceError::NativeBuild(Box::new(e), build))?;
        break;
    }

    Ok(cpath)
}

fn build_task(file: &Taskfile, mut values: MultiValue) -> mlua::Result<Task> {
    let invalid = || {
        mlua::Error::runtime(format!(
            "{} must return one task definition with a run action",
            file.path.display()
        ))
    };
    if values.len() != 1 {
        return Err(invalid());
    }

    let task = Task::from_lua(
        values.pop_front().unwrap(),
        &file.lua,
        "native/build.lua".into(),
        None,
    )?;
    if matches!(task.run, TaskAction::None) {
        return Err(invalid());
    }
    Ok(task)
}

fn native_suffixes() -> &'static [&'static str] {
    if cfg!(windows) {
        &["dll"]
    } else if cfg!(target_os = "macos") {
        &["so", "dylib"]
    } else {
        &["so"]
    }
}
