mod args;

pub use args::{Argument, ResolvedArgs, TaskArgs};

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::{Arc, RwLock},
};

use mlua::{Function, Lua, LuaSerdeExt as _, Thread, Value};
use serde::Deserialize;

use crate::{
    cache::{self, ACTIVE, Call, Config, Invocation, Lookup, Scope, Snapshot, Trace},
    dotenv::{self, EnvironmentAdditions, Selection},
    errors::RunError,
    shell,
    taskfile::Taskfile,
    watch,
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
    pub args: Option<Vec<Argument>>,
    pub aliases: Vec<String>,
    pub private: bool,
    pub quiet: bool,
    pub cache: Option<Config>,
    pub dotenv: Selection,
    pub watch: watch::Config,
}

// Resolve the full declared dependency tree before starting any sibling.
struct PreparedTask {
    task: Arc<Task>,
    target: String,
    args: ResolvedArgs,
    depends: Vec<PreparedTask>,
}

impl PreparedTask {
    fn new(
        task: Arc<Task>,
        tasks: &TaskMap,
        args: TaskArgs,
        target: String,
        stack: &mut Vec<String>,
    ) -> Result<Self, RunError> {
        let task = resolve_alias(task, tasks)?;
        if stack.contains(&task.name) {
            stack.push(task.name.clone());
            return Err(RunError::DependencyCycle(stack.join(" -> ")));
        }
        let args = args.resolve(&task)?;
        stack.push(task.name.clone());
        let mut depends = Vec::new();
        for name in &task.depends {
            let child = tasks
                .get(name)
                .ok_or_else(|| RunError::DependencyNotFound {
                    task: task.name.clone(),
                    search: name.clone(),
                })?;
            depends.push(Self::new(
                child,
                tasks,
                TaskArgs::default(),
                name.clone(),
                stack,
            )?);
        }
        stack.pop();
        Ok(Self {
            task,
            target,
            args,
            depends,
        })
    }

    fn watch(&self, file: &Taskfile, stack: &mut Vec<String>) {
        watch::task(file, &self.task, stack);
        stack.push(self.task.name.clone());
        for dependency in &self.depends {
            dependency.watch(file, stack);
        }
        stack.pop();
    }

    async fn execute(self, lua: Lua) -> Result<Option<Call>, RunError> {
        let (mut stack, locked, parent_tracked) = Scope::parent();
        stack.push(self.task.name.clone());
        let tracked = self.task.cache.is_some() || parent_tracked;
        let scope = Scope {
            stack,
            locked: Cell::new(locked),
            trace: RefCell::new(tracked.then(Trace::default)),
        };
        ACTIVE
            .scope(
                scope,
                self.task
                    .run_scoped(lua, self.depends, self.args, self.target),
            )
            .await
    }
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
            args: None,
            aliases: Vec::new(),
            private,
            quiet: false,
            cache: None,
            dotenv: Selection::Default,
            watch: watch::Config::default(),
        })
    }

    pub fn from_lua(
        value: Value,
        lua: &Lua,
        name: String,
        working_dir: PathBuf,
        doc_comment: Option<String>,
    ) -> mlua::Result<Self> {
        let mut dotenv = Selection::Default;
        let mut watch = watch::Config::default();
        let (action, aliases, args, metadata) = match &value {
            Value::String(cmd) => (
                TaskAction::Shell(cmd.to_string_lossy()),
                Vec::new(),
                None,
                None,
            ),
            Value::Function(function) => (
                TaskAction::Function(function.to_owned()),
                Vec::new(),
                None,
                None,
            ),
            Value::Table(table) => {
                dotenv = table.get("dotenv")?;
                watch = table.get("watch").map_err(|e| {
                    mlua::Error::external(format!("task `{name}`: invalid watch: {e}"))
                })?;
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
                let args = Argument::parse_list(lua, table.get("args")?).map_err(|e| {
                    mlua::Error::external(format!("task `{name}`: invalid args: {e}"))
                })?;
                let metadata: TaskMetadata = lua.from_value(Value::Table(table.to_owned()))?;
                (run, aliases, args, Some(metadata))
            }
            _ => {
                return Err(mlua::Error::external(
                    "invalid task description: expected string, table or function",
                ));
            }
        };

        let metadata = metadata.unwrap_or_default();

        if let Some(config) = &metadata.cache {
            if matches!(action, TaskAction::None) {
                return Err(mlua::Error::external(format!(
                    "task `{name}`: cache requires a shell command or Lua function"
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
            args,
            aliases,
            private,
            quiet,
            cache: metadata.cache,
            dotenv,
            watch,
        })
    }

    pub async fn run(
        self: Arc<Self>,
        lua: Lua,
        tasks: TaskMap,
        args: impl Into<TaskArgs>,
    ) -> Result<(), RunError> {
        self.execute(lua, tasks, args.into(), self.name.clone())
            .await
            .map(|_| ())
    }

    pub(crate) async fn execute(
        self: &Arc<Self>,
        lua: Lua,
        tasks: TaskMap,
        args: TaskArgs,
        target: String,
    ) -> Result<Option<Call>, RunError> {
        let mut stack = Scope::parent().0;
        let prepared = PreparedTask::new(self.clone(), &tasks, args, target, &mut stack)?;
        if watch::active() {
            prepared.watch(&Taskfile::get(&lua), &mut stack);
        }
        prepared.execute(lua).await
    }

    async fn run_scoped(
        self: &Arc<Self>,
        lua: Lua,
        depends: Vec<PreparedTask>,
        args: ResolvedArgs,
        target: String,
    ) -> Result<Option<Call>, RunError> {
        let (locked, tracked) = ACTIVE.with(|s| (s.locked.get(), s.trace.borrow().is_some()));
        let depends = Self::dependencies(&lua, depends, locked).await?;
        let file = Taskfile::get(&lua);
        let env =
            EnvironmentAdditions::load(&file, &self.dotenv).map_err(|error| RunError::Dotenv {
                task: self.name.clone(),
                error,
            })?;
        let variables = Variables {
            args: &args,
            env: &env,
            names: RefCell::default(),
        };
        let command = if let TaskAction::Shell(cmd) = &self.run {
            Some(subst::substitute(cmd, &variables).map_err(|error| {
                RunError::SubstitutionError {
                    task: self.name.clone(),
                    error,
                    command: env.display(cmd).to_owned(),
                }
            })?)
        } else {
            None
        };

        if !tracked {
            self.action(lua, args, command, env).await?;
            return Ok(None);
        }
        let cache_error = |error| RunError::Cache {
            task: self.name.clone(),
            error,
        };
        let _guard =
            if !locked && self.cache.is_some() && matches!(self.run, TaskAction::Function(_)) {
                ACTIVE.with(|s| s.locked.set(true));
                Some(cache::lua_lock(&file).await.map_err(cache_error)?)
            } else {
                None
            };

        let invocation =
            Invocation::new(&args, variables.names.into_inner()).map_err(cache_error)?;
        let fingerprint = invocation.fingerprint(&file, self, &env);
        let reusable = fingerprint.is_some() && depends.is_some();
        let fingerprint = fingerprint.unwrap_or_default();
        let mut trace = Trace::default();
        trace.calls = depends.unwrap_or_default();

        let (pending, trace) = if let Some(config) = &self.cache {
            match config
                .lookup(
                    &file,
                    self,
                    Snapshot::from_trace(fingerprint.clone(), trace),
                    !reusable || watch::forced(&self.name),
                )
                .await
                .map_err(cache_error)?
            {
                Lookup::Hit(hit) => {
                    if watch::active() {
                        hit.watch(&file, &mut Scope::parent().0);
                    }
                    println!("[cached] {}", self.name);
                    return Ok(Some(invocation.finish(target, hit)));
                }
                Lookup::Miss(mut entry) => {
                    let trace = entry.take_trace();
                    (Some(entry), trace)
                }
            }
        } else {
            (None, trace)
        };

        ACTIVE.with(|s| *s.trace.borrow_mut() = reusable.then_some(trace));
        let writing = watch::writing(&self.name);
        self.action(lua, args, command, env).await?;
        drop(writing);
        let Some(trace) = ACTIVE.with(|s| s.trace.take()) else {
            return Ok(None);
        };
        let result = if let Some(entry) = pending {
            entry.save(trace).await.map_err(cache_error)?
        } else {
            Some(Snapshot::from_trace(fingerprint, trace))
        };
        Ok(result.map(|s| invocation.finish(target, s)))
    }

    async fn dependencies(
        lua: &Lua,
        depends: Vec<PreparedTask>,
        locked: bool,
    ) -> Result<Option<Vec<Call>>, RunError> {
        let futures = depends
            .into_iter()
            .map(|task| Box::pin(task.execute(lua.clone())));
        let calls = if locked {
            // Siblings under the same Lua lock can themselves call each other.
            let mut calls = Vec::new();
            for future in futures {
                calls.push(future.await?);
            }
            calls
        } else {
            futures::future::try_join_all(futures).await?
        };
        Ok(calls.into_iter().collect())
    }

    async fn action(
        self: &Arc<Self>,
        lua: Lua,
        args: ResolvedArgs,
        command: Option<String>,
        env: EnvironmentAdditions,
    ) -> Result<(), RunError> {
        match &self.run {
            TaskAction::None => Ok(()),
            TaskAction::Alias(_) => unreachable!("aliases are resolved before execution"),
            TaskAction::Function(function) => {
                let map_err = |error: mlua::Error| RunError::Lua {
                    task: self.name.clone(),
                    error,
                };
                let taskfile = Taskfile::get(&lua);
                let thread = lua.create_thread(function.clone()).map_err(map_err)?;
                taskfile.register(thread.clone(), self.clone());
                let _guard = RunningTaskGuard {
                    taskfile,
                    thread: thread.clone(),
                };
                let vars = args.merge(env.variables());
                let action = thread.into_async::<()>((vars,)).map_err(map_err)?;
                dotenv::CURRENT.scope(env, action).await.map_err(map_err)
            }
            TaskAction::Shell(original_cmd) => {
                self.run_shell(env.display(original_cmd), &command.unwrap(), &env)
                    .await
            }
        }
    }

    async fn run_shell(
        &self,
        original_cmd: &str,
        cmd: &str,
        env: &EnvironmentAdditions,
    ) -> Result<(), RunError> {
        if !self.quiet {
            println!("$ {original_cmd}");
        }

        let code = shell::run_cmd(cmd, &self.working_dir, env)
            .await
            .map_err(|error| RunError::Shell {
                task: self.name.clone(),
                error,
                command: original_cmd.to_owned(),
            })?;

        if watch::restart_on_exit(self, code) {
            return Err(RunError::Restart(code));
        }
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

// Keep the names read by substitution so a dynamic child can be checked
// against the environment without saving its argument values.
struct Variables<'a> {
    args: &'a ResolvedArgs,
    env: &'a EnvironmentAdditions,
    names: RefCell<Vec<String>>,
}

impl<'a> subst::VariableMap<'a> for Variables<'_> {
    type Value = String;

    fn get(&'a self, key: &str) -> Option<Self::Value> {
        if let Some(value) = self.args.get(key) {
            return value.clone();
        }
        self.names.borrow_mut().push(key.to_owned());
        self.env.get(key)?.into_string().ok()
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

pub(crate) fn resolve_alias(task: Arc<Task>, tasks: &TaskMap) -> Result<Arc<Task>, RunError> {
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
