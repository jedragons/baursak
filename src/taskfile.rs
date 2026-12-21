pub(crate) mod native;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

use mlua::{Lua, LuaOptions, MultiValue, StdLib, Table};
use tokio::fs;

use crate::{
    RunOptions,
    builtins::add_builtins,
    errors::WorkspaceError,
    stdlib,
    task::{self, TaskMap},
};

pub(crate) type LuaLock = Arc<tokio::sync::Mutex<Weak<std::fs::File>>>;

pub struct Taskfile {
    pub shared: task::Shared,
    pub lua_lock: LuaLock,
    pub lua: Lua,
    pub path: PathBuf,
    pub dotenv: Mutex<Option<PathBuf>>,
    pub modules: Mutex<Option<Vec<crate::cache::Module>>>,
    pub digest: blake3::Hash,
    pub options: RunOptions,
    pub directory: PathBuf,
    pub tasks: TaskMap,
    pub tools: Mutex<Vec<crate::doctor::Tool>>,
    sources: Mutex<HashMap<String, Option<Vec<String>>>>,
}

impl Taskfile {
    pub async fn load(
        path: PathBuf,
        directory: PathBuf,
        package_path: &str,
        options: RunOptions,
        doctor: bool,
    ) -> Result<Arc<Self>, WorkspaceError> {
        let cpath =
            native::prepare(path.parent(), &directory, package_path, options, doctor).await?;
        let (file, _) = Self::evaluate(path, directory, package_path, &cpath, options).await?;
        Ok(file)
    }

    async fn evaluate(
        path: PathBuf,
        directory: PathBuf,
        package_path: &str,
        cpath: &str,
        options: RunOptions,
    ) -> Result<(Arc<Self>, MultiValue), WorkspaceError> {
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

        let taskfile = Arc::new(Self {
            shared: task::Shared::default(),
            lua_lock: crate::watch::lua_lock(&directory),
            // SAFETY: taskfiles already execute arbitrary commands. Trust their
            // C modules with the VM, keeping the debug library disabled.
            lua: unsafe { Lua::unsafe_new_with(StdLib::ALL_SAFE, LuaOptions::default()) },
            path,
            dotenv: Mutex::default(),
            modules: Mutex::new(Some(Vec::new())),
            digest: blake3::hash(contents.as_bytes()),
            options,
            directory,
            tasks: TaskMap::default(),
            tools: Mutex::default(),
            sources: Mutex::new(sources),
        });

        init_lua(&taskfile, package_path, cpath).map_err(WorkspaceError::CreatingLuaEnvironment)?;

        let values = task::handle::scope(
            None,
            taskfile
                .lua
                .load(contents)
                .set_name(chunk_name)
                .call_async::<MultiValue>(()),
        )
        .await
        .map_err(WorkspaceError::ExecutingScript)?;

        taskfile
            .tasks
            .validate_tools(&taskfile.tools.lock().unwrap())
            .map_err(WorkspaceError::ExecutingScript)?;

        Ok((taskfile, values))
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

    pub fn get(lua: &Lua) -> Arc<Self> {
        lua.app_data_ref::<Weak<Self>>()
            .and_then(|weak| weak.upgrade())
            .expect("App data should be in lua state")
    }
}

pub(crate) fn module_pattern(path: PathBuf) -> String {
    let pattern = path.to_string_lossy();
    if cfg!(windows) {
        return windows_module_pattern(&pattern);
    }
    pattern.into_owned()
}

// Lua replaces every '?' in a search pattern, including the one in the
// verbatim prefix returned by Windows when canonicalizing an explicit -f.
fn windows_module_pattern(pattern: &str) -> String {
    if let Some(share) = pattern.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }

    pattern.strip_prefix(r"\\?\").unwrap_or(pattern).to_owned()
}

pub(crate) fn configure_lua(lua: &Lua) -> mlua::Result<()> {
    // Give siblings, the watcher and Ctrl+C a turn even in CPU-bound Lua.
    lua.set_global_hook(
        mlua::HookTriggers::new().every_nth_instruction(100_000),
        |_, _| Ok(mlua::VmState::Yield),
    )?;

    crate::runner::protect_host(lua)
}

fn init_lua(taskfile: &Arc<Taskfile>, package_path: &str, cpath: &str) -> mlua::Result<()> {
    let lua = &taskfile.lua;

    // A watcher drops and reloads the workspace each pass. A strong reference
    // here would keep every old Lua VM alive through Taskfile::lua.
    lua.set_app_data(Arc::downgrade(taskfile));

    configure_lua(lua)?;

    let package: Table = lua.globals().get("package")?;
    for (field, prefix) in [("path", package_path), ("cpath", cpath)] {
        let current: String = package.get(field)?;
        package.set(field, format!("{prefix};{current}"))?;
    }

    stdlib::wrap(lua, &lua.globals())?;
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
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('@'))
        .last()
        .map(str::to_owned)
}

#[test]
fn windows_patterns_keep_only_the_module_placeholder() {
    assert_eq!(
        windows_module_pattern(r"\\?\C:\project\?.lua"),
        r"C:\project\?.lua"
    );
    assert_eq!(
        windows_module_pattern(r"\\?\UNC\server\share\native\?.dll"),
        r"\\server\share\native\?.dll"
    );
    assert_eq!(
        windows_module_pattern(r"C:\project\?\init.lua"),
        r"C:\project\?\init.lua"
    );
}
