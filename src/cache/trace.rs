//! A call records what actually ran. Rechecking a dynamic call never runs its
//! action, loads a Lua module, or takes a child's cache lock.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    env, io,
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::{
    Config, Patterns, SCHEMA, Snapshot, digest,
    lua::{self, Module},
};
use crate::{
    dotenv::EnvironmentAdditions,
    shell,
    task::{ResolvedArgs, Task, TaskAction, resolve_alias},
    taskfile::Taskfile,
};

tokio::task_local! {
    pub(crate) static ACTIVE: Scope;
}

pub(crate) struct Scope {
    stack: Vec<String>,
    pub locked: Cell<bool>,
    pub outcome: Cell<&'static str>,
    pub trace: RefCell<Option<Trace>>,
    calls: RefCell<Vec<CallSlot>>,
}

pub(crate) type CallSlot = Arc<std::sync::OnceLock<Option<Call>>>;

impl Scope {
    // Reserve in invocation order, even when children finish out of order.
    pub fn reserve() -> CallSlot {
        let slot = CallSlot::default();
        let _ = ACTIVE.try_with(|scope| {
            if scope.trace.borrow().is_some() {
                scope.calls.borrow_mut().push(slot.clone());
            }
        });
        slot
    }

    pub fn finish_calls() {
        for slot in ACTIVE.with(|scope| scope.calls.take()) {
            Self::record(slot.get().cloned().flatten());
        }
    }

    pub fn stack() -> Vec<String> {
        ACTIVE
            .try_with(|scope| scope.stack.clone())
            .unwrap_or_default()
    }

    pub fn for_task(task: &Task) -> Self {
        let mut stack = Self::stack();
        stack.push(task.name.clone());

        let (locked, parent_tracked) = ACTIVE
            .try_with(|s| (s.locked.get(), s.trace.borrow().is_some()))
            .unwrap_or_default();
        let tracked = task.cache.is_some() || parent_tracked;

        Self {
            stack,
            calls: RefCell::default(),
            locked: Cell::new(locked),
            // A successful call that skipped both lookup and action reused a sibling's result.
            outcome: Cell::new("shared"),
            trace: RefCell::new(tracked.then(Trace::default)),
        }
    }

    pub fn record(call: Option<Call>) {
        let _ = ACTIVE.try_with(|scope| {
            let mut trace = scope.trace.borrow_mut();
            match (&mut *trace, call) {
                (Some(t), Some(call)) => t.calls.push(call),
                (_, None) => *trace = None,
                _ => {}
            }
        });
    }
}

pub(super) fn record_module(lua: &mlua::Lua, module: Option<Module>) {
    if ACTIVE
        .try_with(|scope| {
            let mut trace = scope.trace.borrow_mut();
            match (&mut *trace, &module) {
                (Some(t), Some(m)) => t.modules.push(m.clone()),
                (_, None) => *trace = None,
                _ => {}
            }
        })
        .is_ok()
    {
        return;
    }

    // A module loaded while defining tasks can affect even shell metadata.
    let file = Taskfile::get(lua);
    let mut modules = file.modules.lock().unwrap();
    match (&mut *modules, module) {
        (Some(list), Some(module)) => list.push(module),
        (_, None) => *modules = None,
        _ => {}
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Trace {
    pub calls: Vec<Call>,
    modules: Vec<Module>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Call {
    target: String,
    invocation: Invocation,
    snapshot: Arc<Snapshot>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Invocation {
    args: String,
    variables: Vec<String>,
}

impl Invocation {
    pub fn new(args: &ResolvedArgs, variables: Vec<String>) -> io::Result<Self> {
        Ok(Self {
            args: digest(args)?,
            variables,
        })
    }

    pub fn finish(self, target: String, snapshot: Snapshot) -> Call {
        Call {
            target,
            invocation: self,
            snapshot: Arc::new(snapshot),
        }
    }

    pub fn fingerprint(
        &self,
        file: &Taskfile,
        task: &Task,
        env: &EnvironmentAdditions,
    ) -> Option<String> {
        let mut environment = BTreeMap::new();
        for name in task
            .cache
            .iter()
            .flat_map(|c| &c.env)
            .chain(&self.variables)
        {
            environment.insert(name, env.get(name).map(|v| v.into_encoded_bytes()));
        }

        let action = match &task.run {
            TaskAction::Function(f) => (
                "lua",
                lua::signature(&file.lua, mlua::Value::Function(f.clone()))?,
            ),
            TaskAction::Shell(cmd) => ("shell", cmd.clone()),
            TaskAction::None => ("group", String::new()),
            TaskAction::Alias(_) | TaskAction::Member => return None,
        };

        let modules = file.modules.lock().unwrap();
        digest((
            SCHEMA,
            env!("CARGO_PKG_VERSION"),
            env::consts::OS,
            env::consts::ARCH,
            shell::shell_path().as_os_str().as_encoded_bytes(),
            &file.path,
            file.digest.as_bytes(),
            modules.as_ref()?,
            (
                &task.name,
                &task.description,
                &task.aliases,
                &task.args,
                &task.depends,
                &file.directory,
                task.private,
                task.quiet,
                &task.cache,
            ),
            action,
            self,
            environment,
        ))
        .ok()
    }
}

impl Snapshot {
    // A cache hit skips Lua and its run() calls. Restore their watch paths
    // from the validated trace without invoking those tasks again.
    pub fn watch(&self, file: &Taskfile, stack: &mut Vec<String>) {
        for path in self.discovered.paths() {
            crate::watch::file(path);
        }

        for module in &self.trace.modules {
            module.watch(&file.lua);
        }

        for call in &self.trace.calls {
            if let Some(task) = file.tasks.get(&call.target)
                && let Ok(task) = resolve_alias(task, &file.tasks)
            {
                crate::watch::task(file, &task, stack);
                crate::watch::outputs(&task.name, &call.snapshot.outputs);
                stack.push(task.name.clone());
                call.snapshot.watch(file, stack);
                stack.pop();
            }
        }
    }
}

impl Trace {
    pub fn new(calls: Vec<Call>) -> Self {
        Self {
            calls,
            modules: Vec::new(),
        }
    }

    // Declared dependencies have already run. Compare their actual results,
    // ignoring timestamps. Only the remaining (dynamic) calls need inspection.
    pub(super) fn valid(&mut self, file: &Taskfile, declared: &[Call]) -> bool {
        self.modules.iter().all(|m| m.unchanged(&file.lua))
            && self.calls.len() >= declared.len()
            && self
                .calls
                .iter()
                .zip(declared)
                .all(|(a, b)| a.same_result(b))
            && self.calls[declared.len()..]
                .iter_mut()
                .all(|call| call.valid(file).unwrap_or(false))
    }
}

impl Call {
    // Every parent still records its own alias and watches dynamic children.
    pub fn reuse(&self, file: &Taskfile, target: String) -> Self {
        if crate::watch::active() {
            self.snapshot.watch(file, &mut Scope::stack());
        }

        Self {
            target,
            ..self.clone()
        }
    }

    fn same_result(&self, other: &Self) -> bool {
        let (a, b) = (&self.snapshot, &other.snapshot);
        self.target == other.target
            && self.invocation == other.invocation
            && a.fingerprint == b.fingerprint
            && a.inputs.same_contents(&b.inputs)
            && a.discovered.same_contents(&b.discovered)
            && a.outputs.same_contents(&b.outputs)
            && a.trace.modules == b.trace.modules
            && a.trace.calls.len() == b.trace.calls.len()
            && a.trace
                .calls
                .iter()
                .zip(&b.trace.calls)
                .all(|(a, b)| a.same_result(b))
    }

    fn valid(&mut self, file: &Taskfile) -> io::Result<bool> {
        let Some(task) = file
            .tasks
            .get(&self.target)
            .and_then(|t| resolve_alias(t, &file.tasks).ok())
        else {
            return Ok(false);
        };

        let old = Arc::make_mut(&mut self.snapshot);
        let env = EnvironmentAdditions::load(file, &task.dotenv)?;
        if self.invocation.fingerprint(file, &task, &env).as_ref() != Some(&old.fingerprint) {
            return Ok(false);
        }

        if let Some(config) = &task.cache
            // A failed or interrupted independent run removes its entry.
            && (!super::entry_path(file, &task)?.is_file() || !config.verify_files(file, old)?)
        {
            return Ok(false);
        }

        Ok(old.trace.valid(file, &[]))
    }
}

impl Config {
    fn verify_files(&self, file: &Taskfile, old: &mut Snapshot) -> io::Result<bool> {
        let cwd = &file.directory;

        if !old.discovered.refresh(cwd, self.hash)? {
            return Ok(false);
        }

        for (patterns, files, outputs) in [
            (&self.inputs, &mut old.inputs, false),
            (&self.outputs, &mut old.outputs, true),
        ] {
            let mut scan = Patterns::new(patterns)?.scan(cwd)?;
            if (outputs && !scan.all_matched)
                || !scan.files.same_sizes(files)
                || !scan.files.verify_contents(cwd, self.hash, files)?
            {
                return Ok(false);
            }
            *files = scan.files;
        }
        Ok(true)
    }
}
