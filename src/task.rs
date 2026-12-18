mod args;
mod execute;
pub(crate) mod handle;
mod shared;

pub(crate) use execute::LiveRoot;
pub(crate) use shared::Shared;

pub use args::{Argument, ResolvedArgs, TaskArgs};

use std::sync::{Arc, RwLock};

use mlua::{Error, FromLua, Function, Lua, LuaSerdeExt as _, Value};

use crate::{cache::Config, dotenv::Selection, errors::RunError, watch};

tokio::task_local! {
    pub static CURRENT: Arc<Task>;
}

#[derive(Debug, Default)]
pub struct TaskMap {
    tasks: RwLock<Vec<Arc<Task>>>,
}

impl TaskMap {
    pub fn get(&self, name: &str) -> Option<Arc<Task>> {
        let name = if crate::workspace::active() {
            if let Some((path, task)) = crate::workspace::address(name) {
                if !path.is_empty() {
                    return Some(Arc::new(Task {
                        name: name.to_owned(),
                        run: TaskAction::Member,
                        ..Task::default()
                    }));
                }
                task
            } else {
                name
            }
        } else {
            name
        };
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

    pub fn validate_tools(&self, tools: &[crate::doctor::Tool]) -> mlua::Result<()> {
        for task in self.tasks.read().unwrap().iter() {
            for name in &task.tools {
                if !tools.iter().any(|tool| &tool.name == name) {
                    return Err(Error::runtime(format!(
                        "task '{}': undeclared tool '{name}'",
                        task.name
                    )));
                }
            }
        }
        Ok(())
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
    Member,
}

impl TaskAction {
    fn parse(value: Value) -> mlua::Result<Self> {
        match value {
            Value::String(cmd) => Ok(Self::Shell(cmd.to_string_lossy())),
            Value::Function(function) => Ok(Self::Function(function)),
            _ => Err(Error::runtime("expected a shell command or Lua function")),
        }
    }
}

fn parse_names(value: Value, label: &str) -> mlua::Result<Vec<String>> {
    let invalid = || Error::runtime("expected a string or list of strings");
    let names = match value {
        Value::String(name) => vec![name.to_string_lossy()],
        Value::Table(table) => {
            let mut names = Vec::new();

            for entry in table.sequence_values::<Value>() {
                let Value::String(name) = entry? else {
                    return Err(invalid());
                };
                names.push(name.to_string_lossy());
            }

            if table.pairs::<Value, Value>().count() != names.len() {
                return Err(invalid());
            }
            names
        }
        _ => return Err(invalid()),
    };

    if names.iter().any(String::is_empty) {
        return Err(Error::runtime(format!("task {label} cannot be empty")));
    }

    Ok(names)
}

#[derive(Debug, Clone, Default)]
pub struct Task {
    pub name: String,
    pub description: Option<String>,
    pub run: TaskAction,
    pub depends: Vec<String>,
    pub tools: Vec<String>,
    pub args: Option<Vec<Argument>>,
    pub aliases: Vec<String>,
    pub private: bool,
    pub quiet: bool,
    pub cache: Option<Config>,
    pub dotenv: Selection,
    pub watch: watch::Config,
}

impl Task {
    fn new(name: String, description: Option<String>) -> Self {
        Self {
            private: name.starts_with('_'),
            name,
            description,
            ..Self::default()
        }
    }

    pub fn new_alias(
        name: String,
        target: String,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        if name.is_empty() {
            return Err(Error::runtime("alias name cannot be empty"));
        }
        if target.is_empty() {
            return Err(Error::runtime("alias target cannot be empty"));
        }

        let mut task = Self::new(name, doc_comment);
        task.run = TaskAction::Alias(target);
        Ok(task)
    }

    pub fn from_lua(
        value: Value,
        lua: &Lua,
        name: String,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        let mut task = Self::new(name, doc_comment);

        let Value::Table(table) = value else {
            task.run = TaskAction::parse(value)?;
            return Ok(task);
        };

        let mut apply = |key: &str, value| {
            task.set_field(lua, key, value).map_err(|error| {
                Error::external(format!("task `{}`: invalid {key}: {error}", task.name))
            })
        };

        // Preserve the fields that can inherit Lua defaults through __index.
        if table.metatable().is_some() {
            for key in ["dotenv", "watch", "run", "aliases", "args", "tools"] {
                if table.raw_get::<Value>(key)?.is_nil()
                    && let Some(value) = table.get::<Option<Value>>(key)?
                {
                    apply(key, value)?;
                }
            }
        }

        // Read the caller's table without taking ownership of its fields.
        for pair in table.pairs::<String, Value>() {
            let (key, value) = pair?;
            apply(&key, value)?;
        }

        if task.cache.is_some() && matches!(task.run, TaskAction::None) {
            return Err(Error::external(format!(
                "task `{}`: cache requires a shell command or Lua function",
                task.name
            )));
        }

        Ok(task)
    }

    fn set_field(&mut self, lua: &Lua, key: &str, value: Value) -> mlua::Result<()> {
        match key {
            "run" => self.run = TaskAction::parse(value)?,
            "aliases" => self.aliases = parse_names(value, "alias")?,
            "tools" => self.tools = parse_names(value, "tool")?,
            "args" => self.args = Some(Argument::parse_list(lua, value)?),
            "depends" => self.depends = lua.from_value(value)?,
            "description" => {
                let text: String = lua.from_value(value)?;
                self.description = normalize_description(&text);
            }
            "private" => self.private = lua.from_value(value)?,
            "quiet" => self.quiet = lua.from_value(value)?,
            "dotenv" => self.dotenv = Selection::from_lua(value, lua)?,
            "watch" => self.watch = watch::Config::from_lua(value, lua)?,
            "cache" => self.cache = Some(Config::from_lua(value, lua)?),
            _ => return Err(Error::external("unknown task field")),
        }

        Ok(())
    }
}

pub(crate) fn resolve_alias(task: Arc<Task>, tasks: &TaskMap) -> Result<Arc<Task>, RunError> {
    let mut visited = Vec::new();
    let mut current = task;

    while let TaskAction::Alias(target) = &current.run {
        visited.push(current.name.clone());
        let next = tasks.get(target).ok_or_else(|| RunError::AliasNotFound {
            task: current.name.clone(),
            target: target.clone(),
        })?;

        if visited.contains(&next.name) {
            visited.push(next.name.clone());
            return Err(RunError::AliasCycle {
                task: visited[0].clone(),
                cycle: visited.join(" -> "),
            });
        }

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
