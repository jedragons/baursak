use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use mlua::{Lua, StdLib, Table};
use tokio::fs;

use crate::{builtins::add_builtins, errors::WorkspaceError, task::TaskMap};

#[derive(Debug, Clone)]
pub struct Taskfile(Arc<RwLock<TaskfileInner>>);

impl Taskfile {
    pub fn read(&self) -> RwLockReadGuard<TaskfileInner> {
        self.0.read().unwrap()
    }

    pub fn write(&self) -> RwLockWriteGuard<TaskfileInner> {
        self.0.write().unwrap()
    }
}

#[derive(Debug)]
pub struct TaskfileInner {
    pub lua: Lua,
    pub path: PathBuf,
    pub directory: PathBuf,
    pub tasks: TaskMap,
}

pub struct TaskfileLoadOptions {
    pub path: PathBuf,
    pub directory: PathBuf,
    pub package_path: String,
}

impl Taskfile {
    pub async fn load(options: TaskfileLoadOptions) -> Result<Self, WorkspaceError> {
        let TaskfileLoadOptions {
            path,
            directory,
            package_path,
        } = options;

        let contents = fs::read_to_string(&path)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, path.as_path().into()))?;

        let taskfile = Taskfile(Arc::new(RwLock::new(TaskfileInner {
            lua: Lua::new(),
            path,
            directory,
            tasks: TaskMap::default(),
        })));

        let read = taskfile.read();
        let lua = &read.lua;

        init_lua(lua, taskfile.clone(), &package_path)
            .map_err(|e| WorkspaceError::CreatingLuaEnvironment(e))?;

        lua.load(contents)
            .set_name(format!("@{}", read.path.to_string_lossy()))
            .exec_async()
            .await
            .map_err(|e| WorkspaceError::ExecutingScript(e, read.path.as_path().into()))?;

        drop(read);

        Ok(taskfile)
    }

    pub fn get(lua: &Lua) -> Self {
        lua.app_data_ref::<Self>()
            .map(|s| s.clone())
            .expect("App data should be in lua state")
    }

    pub fn tasks(&self) -> TaskMap {
        self.read().tasks.clone()
    }
}

fn init_lua(lua: &Lua, taskfile: Taskfile, package_path: &str) -> Result<(), mlua::Error> {
    lua.set_app_data(taskfile);

    let package: Table = lua.globals().get("package")?;
    let current_package_path: String = package.get("path")?;
    let new_package_path = format!("{package_path};{current_package_path}");
    package.set("path", new_package_path)?;

    lua.load_std_libs(StdLib::ALL_SAFE)?;
    add_builtins(lua, &lua.globals())?;

    Ok(())
}
