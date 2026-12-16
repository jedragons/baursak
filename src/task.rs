use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use mlua::{Function, Lua, LuaSerdeExt as _, Value};
use serde::Deserialize;

use crate::{errors::RunError, shell, taskfile::Taskfile};

#[derive(Debug, Clone, Default)]
pub struct TaskMap {
    tasks: Arc<RwLock<Vec<Arc<Task>>>>,
}

impl TaskMap {
    #[allow(unused)]
    pub fn get(&self, id: &TaskId) -> Option<Arc<Task>> {
        let tasks = self.tasks.read().unwrap();
        tasks
            .iter()
            .find(|t| t.id == *id)
            .or_else(|| {
                tasks
                    .iter()
                    .find(|t| t.aliases.iter().any(|alias| alias == &id.name))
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
}

impl IntoIterator for TaskMap {
    type Item = Arc<Task>;

    type IntoIter = std::vec::IntoIter<Arc<Task>>;

    fn into_iter(self) -> Self::IntoIter {
        self.tasks.read().unwrap().clone().into_iter()
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskId {
    pub name: String,
}

impl TaskId {
    pub fn new(name: String) -> Self {
        Self { name }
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

    #[serde(default = "Vec::new")]
    pub args: Vec<String>,

    #[serde(default = "Vec::new")]
    pub depends: Vec<String>,

    pub working_dir: Option<PathBuf>,

    pub private: Option<bool>,

    pub quiet: Option<bool>,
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
    pub id: TaskId,
    pub description: Option<String>,
    pub run: TaskAction,
    pub working_dir: PathBuf,
    pub depends: Vec<String>,
    pub args: Vec<String>,
    pub aliases: Vec<String>,
    pub private: bool,
    pub quiet: bool,
}

impl Task {
    pub fn new_alias(
        id: TaskId,
        target: String,
        working_dir: PathBuf,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        if id.name.is_empty() {
            return Err(mlua::Error::external("alias name cannot be empty"));
        }
        if target.is_empty() {
            return Err(mlua::Error::external("alias target cannot be empty"));
        }

        let description = doc_comment.as_deref().and_then(normalize_description);
        let private = id.name.starts_with('_');

        Ok(Task {
            working_dir,
            id,
            description,
            run: TaskAction::Alias(target),
            depends: Vec::new(),
            args: Vec::new(),
            aliases: Vec::new(),
            private,
            quiet: false,
        })
    }

    pub fn from_lua(
        value: Value,
        lua: &Lua,
        id: TaskId,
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
            None => doc_comment.as_deref().and_then(normalize_description),
        };

        let private = metadata.private.unwrap_or_else(|| id.name.starts_with('_'));
        let quiet = metadata.quiet.unwrap_or(false);

        Ok(Task {
            working_dir,
            id,
            description,
            run: action,
            depends: metadata.depends,
            args: metadata.args,
            aliases,
            private,
            quiet,
        })
    }

    pub async fn run(
        self: Arc<Self>,
        lua: Lua,
        tasks: TaskMap,
        args: impl IntoTaskArgs,
    ) -> Result<(), RunError> {
        let task = resolve_alias(self, &tasks)?;
        let taskfile = Taskfile::get(&lua);
        let args = args.into_task_args(&task);
        let vars: HashMap<String, String> = std::env::vars().chain(args).collect();
        let run = task.run.clone();
        let depends = task.depends.clone();
        let working_dir = task.working_dir.clone();
        let name: Arc<str> = task.id.name.as_str().into();

        let tasks1 = depends
            .iter()
            .map(|depend| {
                tasks.get(&TaskId::new(depend.clone())).ok_or_else(|| {
                    RunError::DependencyNotFound {
                        task: name.clone(),
                        search: depend.as_str().into(),
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let depends = tasks1;
        futures::future::join_all(
            depends
                .into_iter()
                .map(|t| t.run(lua.clone(), tasks.clone(), ())),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

        match run {
            TaskAction::None => {}
            TaskAction::Alias(_) => unreachable!("aliases are resolved before execution"),

            TaskAction::Function(function) => {
                let map_err = |e: mlua::Error| RunError::Lua {
                    task: name.clone(),
                    error: e,
                };

                let thread = lua.create_thread(function).map_err(map_err)?;
                taskfile.register(thread.clone(), task.clone());
                let result: Result<(), RunError> = match thread.clone().into_async((vars,)) {
                    Ok(f) => f.await.map_err(map_err),
                    Err(e) => Err(map_err(e)),
                };
                taskfile.unregister(&thread);
                result?;
            }

            TaskAction::Shell(original_cmd) => {
                let cmd = subst::substitute(&original_cmd, &vars).map_err(|e| {
                    RunError::SubstitutionError {
                        task: name.clone(),
                        error: e,
                        command: original_cmd.as_str().into(),
                    }
                })?;

                if !task.quiet {
                    println!("$ {cmd}");
                }

                let code =
                    shell::run_cmd(&cmd, &working_dir)
                        .await
                        .map_err(|e| RunError::Shell {
                            task: name.clone(),
                            error: e,
                            command: original_cmd.as_str().into(),
                        })?;

                if code != 0 {
                    return Err(RunError::ExitCode {
                        task: name.clone(),
                        code,
                        command: original_cmd.as_str().into(),
                    });
                }
            }
        };

        Ok(())
    }
}

fn resolve_alias(task: Arc<Task>, tasks: &TaskMap) -> Result<Arc<Task>, RunError> {
    let original_name: Arc<str> = task.id.name.as_str().into();
    let mut visited = vec![task.id.name.clone()];
    let mut current = task;

    while let TaskAction::Alias(target) = &current.run {
        let next =
            tasks
                .get(&TaskId::new(target.clone()))
                .ok_or_else(|| RunError::AliasNotFound {
                    task: current.id.name.as_str().into(),
                    target: target.as_str().into(),
                })?;

        if visited.contains(&next.id.name) {
            visited.push(next.id.name.clone());
            return Err(RunError::AliasCycle {
                task: original_name,
                cycle: visited.join(" -> ").into(),
            });
        }

        visited.push(next.id.name.clone());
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

pub trait IntoTaskArgs {
    fn into_task_args(self, task: &Task) -> HashMap<String, String>;
}

impl IntoTaskArgs for HashMap<String, String> {
    fn into_task_args(self, _metadata: &Task) -> HashMap<String, String> {
        // TODO: check against arguments
        self
    }
}

impl IntoTaskArgs for Vec<String> {
    fn into_task_args(self, task: &Task) -> HashMap<String, String> {
        task.args.clone().into_iter().zip(self.to_vec()).collect()
    }
}

impl IntoTaskArgs for () {
    fn into_task_args(self, _task: &Task) -> HashMap<String, String> {
        // TODO: check if args required
        HashMap::default()
    }
}
