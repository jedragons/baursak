use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use mlua::{Function, Lua, MultiValue, Table, Value};
use tokio::fs;
use walkdir::WalkDir;

use super::Taskfile;
use crate::{
    RunOptions,
    errors::WorkspaceError,
    task::{Task, TaskAction, TaskArgs},
};

pub(crate) async fn prepare(
    taskfile_dir: Option<&Path>,
    directory: &Path,
    package_path: &str,
    options: RunOptions,
    doctor: bool,
) -> Result<String, WorkspaceError> {
    let mut native = native_dirs(directory);
    if taskfile_dir == native[1].parent() {
        native.swap(0, 1);
    }

    let cpath = module_path(&native);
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

fn native_dirs(root: &Path) -> [PathBuf; 2] {
    [root.join("baursak/native"), root.join(".baursak/native")]
}

fn module_path(native: &[PathBuf]) -> String {
    native
        .iter()
        .flat_map(|dir| {
            native_suffixes()
                .iter()
                .map(move |suffix| dir.join(format!("?.{suffix}")))
        })
        .map(super::module_pattern)
        .collect::<Vec<_>>()
        .join(";")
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

pub(crate) fn write_definitions(meta: &Path, cpath: &str) -> mlua::Result<()> {
    let dirs = native_dirs(Path::new("."));
    let mut names = BTreeSet::new();

    for dir in &dirs {
        if !dir.try_exists()? {
            continue;
        }
        for entry in WalkDir::new(dir) {
            let entry = entry.map_err(mlua::Error::external)?;
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            if !entry.file_type().is_file() || !native_suffixes().contains(&ext) {
                continue;
            }

            // Lua resolves game.fx as game/fx.so. Dots in a filename can't
            // round-trip through require and may identify versioned libraries.
            let relative = path.strip_prefix(dir).unwrap().with_extension("");
            if let Some(stem) = relative.to_str()
                && !stem.contains(['.', ':'])
            {
                names.insert(stem.replace(std::path::MAIN_SEPARATOR, "."));
            }
        }
    }

    if names.is_empty() {
        return Ok(());
    }

    // SAFETY: --definitions loads trusted project binaries just like a taskfile.
    // Use Lua's C loader without loading Lua scripts or system modules.
    let lua = unsafe { Lua::unsafe_new() };
    let package: Table = lua.globals().get("package")?;
    package.set("path", "")?;
    package.set("cpath", cpath)?;
    let require: Function = lua.globals().get("require")?;
    let output = meta.join("native");

    for name in names {
        if let Err(error) = write_meta(&require, &name, &output) {
            eprintln!("warning: native definitions for {name}: {error}");
        }
    }
    Ok(())
}

fn write_meta(require: &Function, name: &str, dir: &Path) -> mlua::Result<()> {
    let Value::Table(table) = require.call::<Value>(name)? else {
        return Ok(());
    };
    let Value::Function(meta) = table.raw_get("baursak_meta")? else {
        return Ok(());
    };

    let Value::String(text) = meta.call::<Value>(())? else {
        return Err(mlua::Error::runtime(
            "baursak_meta() must return LuaLS text as a string",
        ));
    };
    let text = text.to_str()?;
    let path = dir.join(format!("{name}.lua"));

    // Avoid waking watchers or exposing partial files to language servers.
    if std::fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
