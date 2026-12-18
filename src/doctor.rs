mod declaration;

pub use declaration::declare;

use std::{collections::HashSet, sync::Arc, time::Duration};

use mlua::{Function, Value};
use semver::{Version, VersionReq};
use tokio::{process::Command, time::timeout};
use unicode_width::UnicodeWidthStr;

use crate::{
    errors::{BaursakError, RunError},
    task::{self, Task, TaskMap},
    taskfile::Taskfile,
};

#[derive(Clone, Default)]
pub struct Tool {
    pub(crate) name: String,
    version: Option<VersionReq>,
    hint: Option<String>,
    check: Option<Function>,
}

impl Tool {
    async fn probe(&self) -> Result<String, String> {
        if let Some(check) = &self.check {
            return match task::handle::scope(None, check.call_async::<Value>(())).await {
                Ok(Value::Boolean(true)) => Ok("custom check passed".into()),
                Ok(Value::Boolean(false)) => Err("custom check failed".into()),
                Ok(_) => Err("custom check must return a boolean".into()),
                Err(error) => Err(format!("custom check failed: {error}")),
            };
        }

        let path = which::which(&self.name).map_err(|_| "missing from PATH")?;
        let Some(required) = &self.version else {
            return Ok(path.display().to_string());
        };

        let mut command = Command::new(path);
        command.arg("--version").kill_on_drop(true);
        let output = timeout(Duration::from_secs(10), command.output())
            .await
            .map_err(|_| "--version timed out")?
            .map_err(|e| format!("could not run --version: {e}"))?;
        if !output.status.success() {
            return Err(format!("--version failed ({})", output.status));
        }

        let actual = [&output.stdout, &output.stderr]
            .into_iter()
            .find_map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .split_whitespace()
                    .find_map(|word| Version::parse(word.strip_prefix('v').unwrap_or(word)).ok())
            })
            .ok_or("could not parse --version output")?;

        if !required.matches(&actual) {
            return Err(format!("found {actual}"));
        }
        Ok(actual.to_string())
    }
}

fn selected_tools(root: Arc<Task>, tasks: &TaskMap) -> Result<HashSet<String>, RunError> {
    let mut names = HashSet::new();
    let mut seen = HashSet::new();
    let mut pending = vec![root];

    while let Some(task) = pending.pop() {
        let task = task::resolve_alias(task, tasks)?;
        if !seen.insert(task.name.clone()) {
            continue;
        }

        names.extend(task.tools.iter().cloned());
        for name in &task.depends {
            let child = tasks
                .get(name)
                .ok_or_else(|| RunError::DependencyNotFound {
                    task: task.name.clone(),
                    search: name.clone(),
                })?;
            pending.push(child);
        }
    }

    Ok(names)
}

pub async fn run(file: &Taskfile, task: Option<Arc<Task>>) -> Result<(), BaursakError> {
    let selected = task
        .map(|root| selected_tools(root, &file.tasks))
        .transpose()?;
    let mut tools = file.tools.lock().unwrap().clone();
    if let Some(selected) = selected {
        tools.retain(|tool| selected.contains(&tool.name));
    }

    let Some(width) = tools.iter().map(|tool| tool.name.width()).max() else {
        println!("No tools declared.");
        return Ok(());
    };

    let mut passed = 0;
    let mut failed = 0;
    for tool in tools {
        let padding = " ".repeat(width - tool.name.width());
        let name = format!("\x1b[1m{}\x1b[0m{padding}", tool.name);
        let required = tool
            .version
            .as_ref()
            .map(|req| format!("  \x1b[2m(requires {req})\x1b[0m"))
            .unwrap_or_default();

        match tool.probe().await {
            Ok(detail) => {
                passed += 1;
                anstream::println!("  \x1b[32m✓\x1b[0m  {name}  {detail}{required}");
            }
            Err(detail) => {
                failed += 1;
                let detail = detail.replace('\n', "\n     ");
                anstream::eprintln!("  \x1b[31m✗\x1b[0m  {name}  {detail}{required}");
                if let Some(hint) = tool.hint {
                    anstream::eprintln!(
                        "     \x1b[36m→\x1b[0m {}",
                        hint.replace('\n', "\n       ")
                    );
                }
            }
        }
    }

    if failed > 0 {
        return Err(BaursakError::Doctor { passed, failed });
    }

    let summary = if passed == 1 {
        "1 tool passed".to_owned()
    } else {
        format!("All {passed} tools passed")
    };
    anstream::println!("\n  \x1b[1;32m{summary}\x1b[0m");
    Ok(())
}
