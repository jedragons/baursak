use std::{
    ops::Deref,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use mlua::{Lua, StdLib, Table, Thread};
use tokio::fs;

use crate::{
    builtins::add_builtins,
    errors::WorkspaceError,
    stdlib::wrap_stdlib,
    task::{Task, TaskMap},
};

#[derive(Debug, Clone)]
pub struct Taskfile(Arc<TaskfileInner>);

impl Deref for Taskfile {
    type Target = TaskfileInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug)]
pub struct TaskfileInner {
    pub lua: Lua,
    pub path: PathBuf,
    pub directory: PathBuf,
    pub tasks: TaskMap,
    running: Running,
}

#[derive(Debug, Default)]
struct Running(Mutex<Vec<(Thread, Arc<Task>)>>);

impl Running {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, thread: Thread, task: Arc<Task>) {
        self.0.lock().unwrap().push((thread, task));
    }

    pub fn unregister(&self, thread: &Thread) {
        self.0.lock().unwrap().retain(|(t, _)| t != thread);
    }

    pub fn get_task(&self, thread: &Thread) -> Option<Arc<Task>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t == thread)
            .map(|(_, task)| task.clone())
    }
}

pub struct TaskfileLoadOptions {
    pub path: PathBuf,
    pub directory: PathBuf,
    pub package_path: String,
}

impl Taskfile {
    pub fn new(path: PathBuf, directory: PathBuf) -> Self {
        Self(Arc::new(TaskfileInner {
            lua: Lua::new(),
            path,
            directory,
            tasks: TaskMap::default(),
            running: Running::new(),
        }))
    }

    pub async fn load(options: TaskfileLoadOptions) -> Result<Self, WorkspaceError> {
        let TaskfileLoadOptions {
            path,
            directory,
            package_path,
        } = options;

        let contents = fs::read_to_string(&path)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, path.as_path().into()))?;

        let taskfile = Taskfile::new(path, directory);

        let lua = &taskfile.lua;

        init_lua(lua, taskfile.clone(), &package_path)
            .map_err(WorkspaceError::CreatingLuaEnvironment)?;

        lua.load(contents)
            .set_name(format!("@{}", taskfile.path.to_string_lossy()))
            .exec_async()
            .await
            .map_err(|e| WorkspaceError::ExecutingScript(e, taskfile.path.as_path().into()))?;

        Ok(taskfile)
    }

    pub fn get(lua: &Lua) -> Self {
        lua.app_data_ref::<Self>()
            .map(|s| s.clone())
            .expect("App data should be in lua state")
    }

    pub fn tasks(&self) -> &TaskMap {
        &self.tasks
    }

    pub fn register(&self, thread: Thread, task: Arc<Task>) {
        self.running.register(thread, task);
    }

    pub fn unregister(&self, thread: &Thread) {
        self.running.unregister(thread);
    }

    pub fn current_task(&self, lua: &Lua) -> Option<Arc<Task>> {
        self.running.get_task(&lua.current_thread())
    }

    pub fn working_dir(&self, lua: &Lua) -> PathBuf {
        self.current_task(lua)
            .map(|t| t.working_dir.clone())
            .unwrap_or_else(|| self.directory.clone())
    }
}

fn init_lua(lua: &Lua, taskfile: Taskfile, package_path: &str) -> Result<(), mlua::Error> {
    lua.set_app_data(taskfile);

    lua.load_std_libs(StdLib::ALL_SAFE)?;

    if !package_path.is_empty() {
        let package: Table = lua.globals().get("package")?;
        let current_package_path: String = package.get("path")?;
        let new_package_path = if current_package_path.is_empty() {
            package_path.to_owned()
        } else {
            format!("{package_path};{current_package_path}")
        };
        package.set("path", new_package_path)?;
    }

    wrap_stdlib(lua)?;
    add_builtins(lua, &lua.globals())?;

    Ok(())
}
