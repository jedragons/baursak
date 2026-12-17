use std::{
    collections::HashMap,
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
    pub dotenv: Mutex<Option<PathBuf>>,
    pub modules: Mutex<Option<Vec<crate::cache::Module>>>,
    pub digest: blake3::Hash,
    pub rerun: bool,
    pub directory: PathBuf,
    pub tasks: TaskMap,
    running: Mutex<Vec<(Thread, Arc<Task>)>>,
    sources: Mutex<HashMap<String, Option<Vec<String>>>>,
}

impl Taskfile {
    pub async fn load(
        path: PathBuf,
        directory: PathBuf,
        package_path: &str,
        rerun: bool,
    ) -> Result<Self, WorkspaceError> {
        crate::watch::file(&path);
        let contents = fs::read_to_string(&path)
            .await
            .map_err(|e| WorkspaceError::ReadingScript(e, path.clone()))?;

        let chunk_name = format!("@{}", path.to_string_lossy());
        let mut sources = HashMap::new();
        sources.insert(
            chunk_name.clone(),
            Some(contents.lines().map(str::to_owned).collect()),
        );

        let taskfile = Self(Arc::new(TaskfileInner {
            lua: Lua::new(),
            path,
            dotenv: Mutex::default(),
            modules: Mutex::new(Some(Vec::new())),
            digest: blake3::hash(contents.as_bytes()),
            rerun,
            directory,
            tasks: TaskMap::default(),
            running: Mutex::default(),
            sources: Mutex::new(sources),
        }));

        init_lua(&taskfile.lua, taskfile.clone(), package_path)
            .map_err(WorkspaceError::CreatingLuaEnvironment)?;

        taskfile
            .lua
            .load(contents)
            .set_name(chunk_name)
            .exec_async()
            .await
            .map_err(WorkspaceError::ExecutingScript)?;

        Ok(taskfile)
    }

    pub fn doc_comment_at(&self, source: &str, line: usize) -> Option<String> {
        let mut sources = self.sources.lock().unwrap();
        let lines = sources.entry(source.to_owned()).or_insert_with(|| {
            let path = source.strip_prefix('@')?;
            let contents = std::fs::read_to_string(path).ok()?;
            Some(contents.lines().map(str::to_owned).collect())
        });
        extract_doc_comment(lines.as_deref()?, line)
    }

    pub fn get(lua: &Lua) -> Self {
        lua.app_data_ref::<std::sync::Weak<TaskfileInner>>()
            .and_then(|weak| weak.upgrade())
            .map(Self)
            .expect("App data should be in lua state")
    }

    pub fn register(&self, thread: Thread, task: Arc<Task>) {
        self.running.lock().unwrap().push((thread, task));
    }

    pub fn unregister(&self, thread: &Thread) {
        self.running.lock().unwrap().retain(|(t, _)| t != thread);
    }

    pub fn current_task(&self, lua: &Lua) -> Option<Arc<Task>> {
        let current = lua.current_thread();
        self.running
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| *t == current)
            .map(|(_, task)| task.clone())
    }

    pub fn working_dir(&self, lua: &Lua) -> PathBuf {
        self.current_task(lua)
            .map(|t| t.working_dir.clone())
            .unwrap_or_else(|| self.directory.clone())
    }
}

fn init_lua(lua: &Lua, taskfile: Taskfile, package_path: &str) -> Result<(), mlua::Error> {
    // A watcher drops and reloads the workspace each pass. A strong reference
    // here would keep every old Lua VM alive through TaskfileInner::lua.
    lua.set_app_data(Arc::downgrade(&taskfile.0));
    if crate::watch::active() {
        // Let the watcher poll for edits and Ctrl+C during CPU-bound Lua tasks.
        lua.set_global_hook(
            mlua::HookTriggers::new().every_nth_instruction(100_000),
            |_, _| Ok(mlua::VmState::Yield),
        )?;
    }
    lua.load_std_libs(StdLib::ALL_SAFE)?;

    if !package_path.is_empty() {
        let package: Table = lua.globals().get("package")?;
        let current: String = package.get("path")?;
        let combined = if current.is_empty() {
            package_path.to_owned()
        } else {
            format!("{package_path};{current}")
        };
        package.set("path", combined)?;
    }

    wrap_stdlib(lua)?;
    add_builtins(lua, &lua.globals())?;
    crate::cache::install(lua)?;
    Ok(())
}

fn extract_doc_comment(lines: &[String], line: usize) -> Option<String> {
    if line <= 1 || line > lines.len() {
        return None;
    }

    lines[..line - 1]
        .iter()
        .rev()
        .map_while(|raw| {
            raw.trim_start()
                .strip_prefix("---")
                .filter(|rest| !rest.starts_with('-'))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('@'))
        .map(str::to_owned)
}
