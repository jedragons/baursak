use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use crate::{
    errors::{BaursakError, RunError},
    task::Task,
    taskfile::Taskfile,
};

#[derive(Default)]
pub(crate) struct Report {
    rows: Vec<(Check, Vec<String>)>,
}

#[derive(PartialEq)]
struct Check {
    name: String,
    version: Option<String>,
    hint: Option<String>,
    result: Result<String, String>,
}

impl Report {
    pub async fn check(
        &mut self,
        file: &Taskfile,
        task: Option<Arc<Task>>,
        project: Option<&str>,
    ) -> Result<Vec<String>, RunError> {
        let mut external = Vec::new();
        let selected = task
            .map(|root| super::selected_tools(root, &file.tasks, &mut external))
            .transpose()?;
        let tools = file.tools.lock().unwrap().clone();
        for tool in tools {
            if selected
                .as_ref()
                .is_some_and(|names| !names.contains(&tool.name))
            {
                continue;
            }
            let check = Check {
                result: tool.probe().await,
                name: tool.name,
                version: tool.version.map(|req| req.to_string()),
                hint: tool.hint,
            };
            // Project-local probes can yield different paths or versions for the same name.
            if let Some(project) = project
                && let Some((_, owners)) = self
                    .rows
                    .iter_mut()
                    .find(|(row, owners)| !owners.is_empty() && *row == check)
            {
                if !owners.iter().any(|name| name == project) {
                    owners.push(project.to_owned());
                }
            } else {
                self.rows
                    .push((check, project.map(str::to_owned).into_iter().collect()));
            }
        }
        Ok(external)
    }

    pub fn finish(self) -> Result<(), BaursakError> {
        let Some(width) = self.rows.iter().map(|(check, _)| check.name.width()).max() else {
            println!("No tools declared.");
            return Ok(());
        };

        let mut passed = 0;
        let mut failed = 0;
        for (check, projects) in self.rows {
            let padding = " ".repeat(width - check.name.width());
            let name = format!("\x1b[1m{}\x1b[0m{padding}", check.name);
            let required = check
                .version
                .map(|req| format!("  \x1b[2m(requires {req})\x1b[0m"))
                .unwrap_or_default();
            match check.result {
                Ok(detail) => {
                    let source = match projects.as_slice() {
                        [] => String::new(),
                        [project] => format!("  ·  {project}"),
                        _ => format!("  ·  {} projects", projects.len()),
                    };
                    passed += 1;
                    anstream::println!("  \x1b[32m✓\x1b[0m  {name}  {detail}{required}{source}");
                }
                Err(detail) => {
                    failed += 1;
                    let detail = detail.replace('\n', "\n     ");
                    anstream::eprintln!("  \x1b[31m✗\x1b[0m  {name}  {detail}{required}");
                    for project in projects {
                        eprintln!("     {project}");
                    }
                    if let Some(hint) = check.hint {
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
}
