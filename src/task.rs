use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock},
};

use mlua::{Function, Lua, LuaSerdeExt as _, Thread, Value};
use serde::Deserialize;

use crate::{
    cache::{Config, Lookup},
    errors::RunError,
    shell,
    taskfile::Taskfile,
};

#[derive(Debug, Clone, Default)]
pub struct TaskMap {
    tasks: Arc<RwLock<Vec<Arc<Task>>>>,
}

impl TaskMap {
    pub fn get(&self, name: &str) -> Option<Arc<Task>> {
        let tasks = self.tasks.read().unwrap();
        tasks
            .iter()
            .find(|t| t.name == name)
            .or_else(|| {
                tasks
                    .iter()
                    .find(|t| t.aliases.iter().any(|alias| alias == name))
            })
            .cloned()
    }

    pub fn insert(&self, task: Task) {
        self.tasks.write().unwrap().push(Arc::new(task));
    }

    pub fn first_public(&self) -> Option<Arc<Task>> {
        self.tasks
            .read()
            .unwrap()
            .iter()
            .find(|t| !t.private)
            .cloned()
    }

    pub fn public_tasks(&self) -> Vec<Arc<Task>> {
        self.tasks
            .read()
            .unwrap()
            .iter()
            .filter(|t| !t.private)
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub enum TaskAction {
    #[default]
    None,
    Function(Function),
    Shell(String),
    Alias(String),
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct TaskMetadata {
    pub description: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub depends: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub private: Option<bool>,
    pub quiet: Option<bool>,
    pub cache: Option<Config>,
}

fn parse_aliases(value: Value) -> mlua::Result<Vec<String>> {
    match value {
        Value::Nil => Ok(Vec::new()),
        Value::String(alias) => Ok(vec![alias.to_string_lossy()]),
        Value::Table(table) => {
            let mut aliases = Vec::new();
            for val in table.sequence_values::<Value>() {
                let Value::String(s) = val? else {
                    return Err(mlua::Error::external(
                        "invalid aliases: expected string or list of strings",
                    ));
                };
                aliases.push(s.to_string_lossy());
            }
            if table.pairs::<Value, Value>().count() != aliases.len() {
                return Err(mlua::Error::external(
                    "invalid aliases: expected string or list of strings",
                ));
            }
            Ok(aliases)
        }
        _ => Err(mlua::Error::external(
            "invalid aliases: expected string or list of strings",
        )),
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub name: String,
    pub description: Option<String>,
    pub run: TaskAction,
    pub working_dir: PathBuf,
    pub depends: Vec<String>,
    pub args: Vec<String>,
    pub aliases: Vec<String>,
    pub private: bool,
    pub quiet: bool,
    pub cache: Option<Config>,
}

impl Task {
    pub fn new_alias(
        name: String,
        target: String,
        working_dir: PathBuf,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        if name.is_empty() {
            return Err(mlua::Error::external("alias name cannot be empty"));
        }
        if target.is_empty() {
            return Err(mlua::Error::external("alias target cannot be empty"));
        }

        let private = name.starts_with('_');

        Ok(Task {
            name,
            description: doc_comment,
            run: TaskAction::Alias(target),
            working_dir,
            depends: Vec::new(),
            args: Vec::new(),
            aliases: Vec::new(),
            private,
            quiet: false,
            cache: None,
        })
    }

    pub fn from_lua(
        value: Value,
        lua: &Lua,
        name: String,
        working_dir: PathBuf,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        let (action, aliases, metadata) = match &value {
            Value::String(cmd) => (TaskAction::Shell(cmd.to_string_lossy()), Vec::new(), None),
            Value::Function(function) => {
                (TaskAction::Function(function.to_owned()), Vec::new(), None)
            }
            Value::Table(table) => {
                let run = match table.get("run")? {
                    Value::String(cmd) => TaskAction::Shell(cmd.to_string_lossy()),
                    Value::Function(function) => TaskAction::Function(function),
                    Value::Nil => TaskAction::None,
                    _ => {
                        return Err(mlua::Error::external(
                            "invalid action: expected string or function",
                        ));
                    }
                };
                table.remove("run")?;
                let aliases = parse_aliases(table.get("aliases")?)?;
                table.remove("aliases")?;
                let metadata: TaskMetadata = lua.from_value(Value::Table(table.to_owned()))?;
                (run, aliases, Some(metadata))
            }
            _ => {
                return Err(mlua::Error::external(
                    "invalid task description: expected string, table or function",
                ));
            }
        };

        let metadata = metadata.unwrap_or_default();

        if let Some(config) = &metadata.cache {
            if !matches!(action, TaskAction::Shell(_)) {
                return Err(mlua::Error::external(format!(
                    "task `{name}`: cache requires a shell command, \
                     Lua functions and tasks without run are unsupported"
                )));
            }
            config
                .validate()
                .map_err(|e| mlua::Error::external(format!("task `{name}`: invalid cache: {e}")))?;
        }

        if aliases.iter().any(|a| a.is_empty()) {
            return Err(mlua::Error::external("task alias cannot be empty"));
        }

        let working_dir = match metadata.working_dir {
            Some(dir) if dir.is_relative() => working_dir.join(dir),
            Some(dir) => dir,
            None => working_dir,
        };
        let description = match metadata.description {
            Some(raw) => normalize_description(&raw),
            None => doc_comment,
        };
        let private = metadata.private.unwrap_or_else(|| name.starts_with('_'));
        let quiet = metadata.quiet.unwrap_or(false);

        Ok(Task {
            name,
            description,
            run: action,
            working_dir,
            depends: metadata.depends,
            args: metadata.args,
            aliases,
            private,
            quiet,
            cache: metadata.cache,
        })
    }

    pub async fn run(
        self: Arc<Self>,
        lua: Lua,
        tasks: TaskMap,
        args: impl Into<TaskArgs>,
    ) -> Result<(), RunError> {
        let task = resolve_alias(self, &tasks)?;
        let taskfile = Taskfile::get(&lua);
        let args = args.into();
        let vars: HashMap<String, String> = std::env::vars().chain(args.bind(&task)).collect();

        let depends = task
            .depends
            .iter()
            .map(|depend| {
                tasks
                    .get(depend)
                    .ok_or_else(|| RunError::DependencyNotFound {
                        task: task.name.clone(),
                        search: depend.clone(),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;

        futures::future::try_join_all(
            depends
                .into_iter()
                .map(|t| t.run(lua.clone(), tasks.clone(), TaskArgs::default())),
        )
        .await?;

        match &task.run {
            TaskAction::None => {}
            TaskAction::Alias(_) => unreachable!("aliases are resolved before execution"),

            TaskAction::Function(function) => {
                let map_err = |error: mlua::Error| RunError::Lua {
                    task: task.name.clone(),
                    error,
                };

                let thread = lua.create_thread(function.clone()).map_err(map_err)?;
                taskfile.register(thread.clone(), task.clone());
                let _guard = RunningTaskGuard {
                    taskfile: taskfile.clone(),
                    thread: thread.clone(),
                };
                match thread.into_async::<()>((vars,)) {
                    Ok(fut) => fut.await.map_err(map_err)?,
                    Err(e) => return Err(map_err(e)),
                }
            }

            TaskAction::Shell(original_cmd) => {
                let cmd = subst::substitute(original_cmd, &vars).map_err(|error| {
                    RunError::SubstitutionError {
                        task: task.name.clone(),
                        error,
                        command: original_cmd.clone(),
                    }
                })?;

                let Some(config) = &task.cache else {
                    return task.run_shell(original_cmd, &cmd).await;
                };

                let cache_error = |error| RunError::Cache {
                    task: task.name.clone(),
                    error,
                };
                let lookup = config
                    .lookup(&taskfile, &task, &cmd, &args)
                    .await
                    .map_err(cache_error)?;

                match lookup {
                    Lookup::Hit => println!("[cached] {}", task.name),
                    Lookup::Miss(entry) => {
                        task.run_shell(original_cmd, &cmd).await?;
                        entry.save().await.map_err(cache_error)?;
                    }
                }
            }
        }

        Ok(())
    }

    async fn run_shell(&self, original_cmd: &str, cmd: &str) -> Result<(), RunError> {
        if !self.quiet {
            println!("$ {cmd}");
        }

        let code = shell::run_cmd(cmd, &self.working_dir)
            .await
            .map_err(|error| RunError::Shell {
                task: self.name.clone(),
                error,
                command: original_cmd.to_owned(),
            })?;

        if code != 0 {
            return Err(RunError::ExitCode {
                task: self.name.clone(),
                code,
                command: original_cmd.to_owned(),
            });
        }

        Ok(())
    }
}

struct RunningTaskGuard {
    taskfile: Taskfile,
    thread: Thread,
}

impl Drop for RunningTaskGuard {
    fn drop(&mut self) {
        self.taskfile.unregister(&self.thread);
    }
}

fn resolve_alias(task: Arc<Task>, tasks: &TaskMap) -> Result<Arc<Task>, RunError> {
    let original_name = task.name.clone();
    let mut visited = vec![task.name.clone()];
    let mut current = task;

    while let TaskAction::Alias(target) = &current.run {
        let next = tasks.get(target).ok_or_else(|| RunError::AliasNotFound {
            task: current.name.clone(),
            target: target.clone(),
        })?;

        if visited.contains(&next.name) {
            visited.push(next.name.clone());
            return Err(RunError::AliasCycle {
                task: original_name,
                cycle: visited.join(" -> "),
            });
        }

        visited.push(next.name.clone());
        current = next;
    }

    Ok(current)
}

fn normalize_description(raw: &str) -> Option<String> {
    raw.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

#[derive(Default, serde::Serialize)]
pub struct TaskArgs {
    positional: Vec<String>,
    named: BTreeMap<String, String>,
}

impl TaskArgs {
    fn bind(&self, task: &Task) -> impl Iterator<Item = (String, String)> {
        task.args
            .iter()
            .cloned()
            .zip(self.positional.iter().cloned())
            .chain(self.named.iter().map(|(k, v)| (k.clone(), v.clone())))
    }
}

impl From<HashMap<String, String>> for TaskArgs {
    fn from(named: HashMap<String, String>) -> Self {
        Self {
            named: named.into_iter().collect(),
            ..Self::default()
        }
    }
}

impl From<Vec<String>> for TaskArgs {
    fn from(positional: Vec<String>) -> Self {
        Self {
            positional,
            ..Self::default()
        }
    }
}
