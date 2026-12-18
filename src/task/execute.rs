use std::{cell::RefCell, sync::Arc, time::Instant};

use super::{CURRENT, ResolvedArgs, Task, TaskAction, TaskArgs, TaskMap, resolve_alias};
use crate::{
    cache::{self, ACTIVE, Call, Invocation, Lookup, Scope, Snapshot, Trace},
    dotenv::{self, EnvironmentAdditions},
    errors::RunError,
    shell,
    taskfile::Taskfile,
    watch,
    workspace::output,
};

// A watch restart or a failed sibling can drop a running task mid-execution.
struct TaskTimer {
    name: String,
    start: Instant,
    status: &'static str,
}

impl Drop for TaskTimer {
    fn drop(&mut self) {
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        eprintln!("[timing] {}: {ms:.2} ms ({})", self.name, self.status);
    }
}

// Resolve the full declared dependency tree before starting any sibling.
struct PreparedTask {
    dependency: bool,
    task: Arc<Task>,
    target: String,
    args: ResolvedArgs,
    depends: Vec<PreparedTask>,
    inbox: Option<super::handle::Inbox>,
}

impl PreparedTask {
    fn new(
        task: Arc<Task>,
        tasks: &TaskMap,
        args: Option<TaskArgs>,
        target: String,
        stack: &mut Vec<String>,
    ) -> Result<Self, RunError> {
        let task = resolve_alias(task, tasks)?;
        if stack.contains(&task.name) {
            stack.push(task.name.clone());
            return Err(RunError::DependencyCycle(stack.join(" -> ")));
        }

        let dependency = args.is_none();
        let args = args.unwrap_or_default().resolve(&task)?;
        stack.push(task.name.clone());
        let mut depends = Vec::new();
        for name in &task.depends {
            let child = tasks
                .get(name)
                .ok_or_else(|| RunError::DependencyNotFound {
                    task: task.name.clone(),
                    search: name.clone(),
                })?;
            depends.push(Self::new(child, tasks, None, name.clone(), stack)?);
        }
        stack.pop();

        Ok(Self {
            dependency,
            task,
            target,
            args,
            depends,
            inbox: None,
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

    async fn execute(self, file: &Arc<Taskfile>) -> Result<Option<Call>, RunError> {
        let mut timer = file.options.timings.then(|| TaskTimer {
            name: output::task_name(&self.task.name),
            start: Instant::now(),
            status: "cancelled",
        });

        let scope = Scope::for_task(&self.task);
        ACTIVE
            .scope(scope, async {
                // Each nested Lua run() polls another task on this thread. Keep
                // the execution state off the small Windows main-thread stack.
                let result = Box::pin(self.run_scoped(file)).await;

                if let Some(timer) = &mut timer {
                    timer.status = match &result {
                        Ok(_) => ACTIVE.with(|s| s.outcome.get()),
                        Err(RunError::Restart(_)) => "restart",
                        Err(_) => "failed",
                    };
                }
                result
            })
            .await
    }

    async fn run_scoped(self, file: &Arc<Taskfile>) -> Result<Option<Call>, RunError> {
        // A later parent may need a trace even if the first parent is uncached.
        if self.dependency {
            ACTIVE.with(|s| *s.trace.borrow_mut() = Some(Trace::default()));
        }

        let locked = ACTIVE.with(|s| s.locked.get());
        let depends = Self::dependencies(file, self.depends, locked).await?;
        let task = self.task;
        if matches!(task.run, TaskAction::Member) {
            Box::pin(crate::workspace::invoke(
                &task.name,
                self.args.unbound(),
                self.inbox,
                self.dependency,
            ))
            .await?;
            // The remote task owns its cache. Never save an incomplete local trace.
            return Ok(None);
        }

        let env =
            EnvironmentAdditions::load(file, &task.dotenv).map_err(|error| RunError::Dotenv {
                task: task.name.clone(),
                error,
            })?;

        let cached_lua = task.cache.is_some() && matches!(task.run, TaskAction::Function(_));
        let context = self.dependency.then(|| (self.args.clone(), env.clone()));
        let action = Box::pin(Self::run_action(
            task.clone(),
            file,
            self.args,
            self.target.clone(),
            env,
            self.inbox,
            depends,
        ));
        let action = Box::pin(crate::workspace::shared_action(file, &task.name, action));
        if self.dependency || cached_lua {
            file.shared
                .run(file, &task.name, self.target, context, action)
                .await
        } else {
            action.await
        }
    }

    async fn run_action(
        task: Arc<Task>,
        file: &Arc<Taskfile>,
        args: ResolvedArgs,
        target: String,
        env: EnvironmentAdditions,
        inbox: Option<super::handle::Inbox>,
        depends: Option<Vec<Call>>,
    ) -> Result<Option<Call>, RunError> {
        let (locked, tracked) = ACTIVE.with(|s| (s.locked.get(), s.trace.borrow().is_some()));

        let variables = Variables {
            args: &args,
            env: &env,
            names: RefCell::default(),
        };
        let command = variables.command(&task)?;

        if file.options.explain && task.cache.is_none() {
            eprintln!("[cache] {}: disabled", output::task_name(&task.name));
        }

        if !tracked {
            task.action(args, command, env, inbox).await?;
            return Ok(None);
        }

        let cache_error = |error| RunError::Cache {
            task: task.name.clone(),
            error,
        };

        let _guard =
            if !locked && task.cache.is_some() && matches!(task.run, TaskAction::Function(_)) {
                ACTIVE.with(|s| s.locked.set(true));
                Some(cache::lua_lock(file).await.map_err(cache_error)?)
            } else {
                None
            };

        let invocation =
            Invocation::new(&args, variables.names.into_inner()).map_err(cache_error)?;
        let fingerprint = invocation.fingerprint(file, &task, &env);
        let reusable = fingerprint.is_some() && depends.is_some();
        let fingerprint = fingerprint.unwrap_or_default();
        let mut trace = Trace::new(depends.unwrap_or_default());

        let mut pending = None;
        if let Some(config) = &task.cache {
            let snapshot = Snapshot::from_trace(fingerprint.clone(), trace);
            let bypass = if !reusable {
                Some("task or dependency cannot be fingerprinted")
            } else if file.options.rerun {
                Some("--rerun")
            } else if watch::forced(&task.name) {
                Some("watch restart")
            } else {
                None
            };
            let lookup = config
                .lookup(file, &task, snapshot, bypass)
                .await
                .map_err(cache_error)?;

            match lookup {
                Lookup::Hit(hit) => {
                    if watch::active() {
                        watch::outputs(&task.name, &hit.outputs);
                        hit.watch(file, &mut Scope::stack());
                    }

                    ACTIVE.with(|s| s.outcome.set("cached"));
                    println!("[cached] {}", output::task_name(&task.name));
                    return Ok(Some(invocation.finish(target, hit)));
                }
                Lookup::Miss(mut entry) => {
                    trace = entry.take_trace();
                    pending = Some(entry);
                }
            }
        }

        ACTIVE.with(|s| *s.trace.borrow_mut() = reusable.then_some(trace));
        {
            let _writing = watch::writing(&task.name);
            task.action(args, command, env, inbox).await?;
        }

        if let Some(entry) = &mut pending
            && !entry.discover().await.map_err(cache_error)?
        {
            return Ok(None);
        }

        Scope::finish_calls();
        let Some(trace) = ACTIVE.with(|s| s.trace.take()) else {
            if let Some(entry) = pending {
                entry.explain("not saved (incomplete dependency trace)");
            }
            return Ok(None);
        };

        let result = if let Some(entry) = pending {
            entry.save(trace).await.map_err(cache_error)?
        } else {
            Some(Snapshot::from_trace(fingerprint, trace))
        };
        if let Some(snapshot) = &result {
            watch::outputs(&task.name, &snapshot.outputs);
        }
        Ok(result.map(|s| invocation.finish(target, s)))
    }

    async fn dependencies(
        file: &Arc<Taskfile>,
        depends: Vec<PreparedTask>,
        locked: bool,
    ) -> Result<Option<Vec<Call>>, RunError> {
        let futures = depends.into_iter().map(|task| Box::pin(task.execute(file)));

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
}

impl Task {
    pub(crate) async fn execute(
        self: Arc<Self>,
        file: &Arc<Taskfile>,
        args: TaskArgs,
        target: String,
    ) -> Result<Option<Call>, RunError> {
        self.execute_with_inbox(file, args, target, None).await
    }

    pub(crate) async fn execute_with_inbox(
        self: Arc<Self>,
        file: &Arc<Taskfile>,
        args: TaskArgs,
        target: String,
        inbox: Option<super::handle::Inbox>,
    ) -> Result<Option<Call>, RunError> {
        let mut stack = Scope::stack();
        let mut prepared = PreparedTask::new(self, &file.tasks, Some(args), target, &mut stack)?;

        prepared.inbox = inbox;
        if watch::active() {
            prepared.watch(file, &mut stack);
        }

        prepared.execute(file).await
    }

    async fn action(
        self: &Arc<Self>,
        args: ResolvedArgs,
        command: Option<String>,
        env: EnvironmentAdditions,
        inbox: Option<super::handle::Inbox>,
    ) -> Result<(), RunError> {
        ACTIVE.with(|s| s.outcome.set("ok"));
        match &self.run {
            TaskAction::None => Ok(()),
            TaskAction::Member => {
                Box::pin(crate::workspace::invoke(
                    &self.name,
                    args.unbound(),
                    inbox,
                    false,
                ))
                .await
            }
            TaskAction::Alias(_) => unreachable!("aliases are resolved before execution"),
            TaskAction::Function(function) => {
                // call_async owns the Lua coroutine and cancels pending callbacks
                // (including sh) when watch mode drops the invocation.
                let vars = args.merge(env.variables());
                let action = super::handle::scope(inbox, function.call_async::<()>(vars));
                CURRENT
                    .scope(self.clone(), dotenv::CURRENT.scope(env, action))
                    .await
                    .map_err(|error| RunError::Lua {
                        task: self.name.clone(),
                        error,
                    })
            }
            TaskAction::Shell(original_cmd) => {
                self.run_shell(env.display(original_cmd), &command.unwrap(), &env, inbox)
                    .await
            }
        }
    }

    async fn run_shell(
        &self,
        original_cmd: &str,
        cmd: &str,
        env: &EnvironmentAdditions,
        inbox: Option<super::handle::Inbox>,
    ) -> Result<(), RunError> {
        output::echo(self, original_cmd);

        let code = shell::run_cmd(cmd, env, inbox)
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

impl Variables<'_> {
    fn command(&self, task: &Task) -> Result<Option<String>, RunError> {
        Ok(if let TaskAction::Shell(cmd) = &task.run {
            Some(
                subst::substitute(cmd, self).map_err(|error| RunError::SubstitutionError {
                    task: task.name.clone(),
                    error,
                    command: self.env.display(cmd).to_owned(),
                })?,
            )
        } else {
            None
        })
    }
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

// A live root owns its VM while a fresh workspace builds the next version.
// Only dependencies use the cache here. A service must always start and
// cannot hold a cache lock across subsequent rebuilds.
pub(crate) struct LiveRoot {
    pub file: Arc<Taskfile>,
    pub task: Arc<Task>,
    pub env: EnvironmentAdditions,
    args: ResolvedArgs,
    command: Option<String>,
    signature: Option<String>,
}

impl LiveRoot {
    pub async fn prepare(
        file: &Arc<Taskfile>,
        task: Arc<Task>,
        args: TaskArgs,
    ) -> Result<Self, RunError> {
        let target = task.name.clone();
        let prepared = PreparedTask::new(task, &file.tasks, Some(args), target, &mut Vec::new())?;
        prepared.watch(file, &mut Vec::new());

        let task = prepared.task;
        ACTIVE
            .scope(
                Scope::for_task(&task),
                PreparedTask::dependencies(file, prepared.depends, false),
            )
            .await?;

        let args = prepared.args;
        let env =
            EnvironmentAdditions::load(file, &task.dotenv).map_err(|error| RunError::Dotenv {
                task: task.name.clone(),
                error,
            })?;
        let command = Variables {
            args: &args,
            env: &env,
            names: RefCell::default(),
        }
        .command(&task)?;
        let signature = match &task.run {
            TaskAction::Function(f) => {
                cache::signature(&file.lua, mlua::Value::Function(f.clone()))
                    .or_else(|| Some(file.digest.to_string()))
            }
            _ => None,
        };

        Ok(Self {
            file: file.clone(),
            task,
            args,
            env,
            command,
            signature,
        })
    }

    pub fn differs(&self, other: &Self) -> bool {
        self.file.path != other.file.path
            || self.task.name != other.task.name
            || self.file.directory != other.file.directory
            || self.args != other.args
            || self.env != other.env
            || self.command != other.command
            || self.signature != other.signature
    }

    pub async fn run(&self, inbox: Option<super::handle::Inbox>) -> Result<(), RunError> {
        ACTIVE
            .scope(
                Scope::for_task(&self.task),
                self.task.action(
                    self.args.clone(),
                    self.command.clone(),
                    self.env.clone(),
                    inbox,
                ),
            )
            .await
    }
}
