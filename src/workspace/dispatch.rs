use std::{
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::{
    Workspace,
    config::{Config, address, label},
    output,
};
use crate::{
    Cli, RunOptions,
    cache::Scope,
    errors::{BaursakError, RunError, WorkspaceError},
    task::{TaskArgs, handle::Inbox},
};

#[derive(Default, Deserialize, Serialize)]
struct Request {
    stack: Vec<String>,
    args: TaskArgs,
    optional: bool,
    shared: Option<PathBuf>,
    dependency: bool,
}

struct Session {
    config: Config,
    options: RunOptions,
    jobs: usize,
    request: Option<Request>,
    temporary: OnceLock<tempfile::TempDir>,
    palette: output::Palette,
}

tokio::task_local! {
    static SESSION: Session;
}

pub fn active() -> bool {
    SESSION.try_with(|_| ()).is_ok()
}

pub(super) fn piped() -> bool {
    SESSION
        .try_with(|s| s.request.is_some() && s.jobs > 1)
        .unwrap_or(false)
}

pub(super) fn style(project: &str) -> &'static str {
    SESSION.with(|s| s.palette.style(project))
}

pub(super) fn local_id(task: &str) -> Option<String> {
    SESSION
        .try_with(|s| {
            if address(task).is_some() {
                return Some(task.to_owned());
            }
            let cwd = env::current_dir().ok()?;
            let project = cwd.strip_prefix(&s.config.root).ok()?;
            Some(format!("//{}:{task}", label(project)))
        })
        .ok()
        .flatten()
}

pub fn within(dir: &Path) -> bool {
    SESSION
        .try_with(|s| dir.starts_with(&s.config.root))
        .unwrap_or(true)
}

pub fn included(dir: &Path) -> bool {
    SESSION
        .try_with(|s| {
            dir == s.config.root
                || dir
                    .strip_prefix(&s.config.root)
                    .is_ok_and(|p| s.config.is_member(p))
        })
        .unwrap_or(true)
}

pub fn optional() -> bool {
    SESSION
        .try_with(|s| s.request.as_ref().is_some_and(|r| r.optional))
        .unwrap_or(false)
}

pub fn args() -> Option<TaskArgs> {
    SESSION
        .try_with(|s| s.request.as_ref().map(|r| r.args.clone()))
        .ok()
        .flatten()
}

pub async fn enter<T>(
    mut cli: Cli,
    action: impl AsyncFnOnce(&Cli) -> Result<T, BaursakError>,
) -> Result<T, BaursakError> {
    let Some(config) = Config::find(&cli.directory).await? else {
        if cli.subcommand.members
            || cli.all
            || cli.workspace_request.is_some()
            || cli
                .task
                .as_deref()
                .is_some_and(|name| name.starts_with("//"))
        {
            return Err(WorkspaceError::Config("no baursak/workspace.lua found".into()).into());
        }
        return action(&cli).await;
    };

    let request = cli
        .workspace_request
        .take()
        .map(|s| serde_json::from_str::<Request>(&s))
        .transpose()
        .map_err(|e| WorkspaceError::Config(e.to_string()))?;
    if request.is_some() {
        cli.exact = true;
    } else if let Some((selector, task)) = cli.task.as_deref().and_then(address) {
        if cli.file.is_some() || task.is_empty() {
            return Err(
                WorkspaceError::Config("expected a qualified task without --file".into()).into(),
            );
        }
        let selection = config.select(&cli.directory, selector)?;
        if selection.wildcard {
            if cli.watch || cli.subcommand.doctor || cli.subcommand.list || cli.subcommand.dump {
                return Err(
                    WorkspaceError::Config("a task glob requires a regular run".into()).into(),
                );
            }
        } else {
            cli.directory = config.root.join(&selection.dirs[0]);
            cli.task = Some(task.to_owned());
            cli.exact = true;
        }
    }

    let session = Session {
        config,
        options: cli.options,
        jobs: cli.jobs.get(),
        temporary: OnceLock::new(),
        palette: output::Palette::default(),
        request,
    };
    SESSION.scope(session, action(&cli)).await
}

pub async fn bulk(cli: &Cli) -> Option<Result<(), BaursakError>> {
    if !active() {
        return None;
    }
    if !cli.exact
        && let Some(name) = cli.task.as_deref().filter(|name| address(name).is_some())
    {
        return Some(
            invoke(name, TaskArgs::from_cli(&cli.args), None, false)
                .await
                .map_err(Into::into),
        );
    }
    let at_root = SESSION.with(|s| cli.directory == s.config.root);
    if cli.subcommand.members
        || cli.all
        || (at_root && cli.subcommand.doctor && cli.task.is_none() && cli.file.is_none())
    {
        return Some(all(cli).await);
    }
    None
}

async fn all(cli: &Cli) -> Result<(), BaursakError> {
    let (root, members) = SESSION.with(|s| (s.config.root.clone(), s.config.projects()));
    let members = members?;
    if cli.subcommand.members {
        for member in members {
            println!("//{}", label(&member));
        }
        return Ok(());
    }

    let mut report = crate::doctor::Report::default();
    let mut member_cli = cli.clone();
    member_cli.exact = true;
    member_cli.file = None;
    for member in std::iter::once(std::path::PathBuf::new()).chain(members) {
        member_cli.directory = root.join(&member);
        let id = format!("//{}", label(&member));
        let project = match Workspace::load(&member_cli, false).await {
            Err(BaursakError::Workspace(WorkspaceError::NoTaskFileFound))
                if member.as_os_str().is_empty() =>
            {
                continue;
            }
            result => result.map_err(|e| WorkspaceError::Config(format!("{id}: {e}")))?,
        };
        if cli.subcommand.doctor {
            report.check(&project.file, None, Some(&id)).await?;
        } else {
            println!("{id}");
            crate::cli::list_tasks(&project);
        }
    }
    if cli.subcommand.doctor {
        report.finish()?;
    }
    Ok(())
}

pub async fn invoke(
    name: &str,
    args: TaskArgs,
    inbox: Option<Inbox>,
    dependency: bool,
) -> Result<(), RunError> {
    let (selector, task) = address(name).expect("workspace address");
    let from = env::current_dir().map_err(failure)?;
    let (root, selection, mut stack, options, jobs) = SESSION.with(|s| {
        let config = &s.config;
        let mut stack = s
            .request
            .as_ref()
            .map(|r| r.stack.clone())
            .unwrap_or_default();
        let caller = label(&config.nearest(&from));
        for local in Scope::stack() {
            if address(&local).is_none() {
                stack.push(format!("//{caller}:{local}"));
            }
        }
        (
            config.root.clone(),
            config.select(&from, selector),
            stack,
            s.options,
            s.jobs,
        )
    });

    let selection = selection.map_err(failure)?;
    if task.is_empty() {
        return Err(failure("expected task after ':'"));
    }
    let shared = SESSION.with(|s| -> Result<_, RunError> {
        if let Some(request) = &s.request {
            return Ok(request.shared.clone());
        }
        // Each watch pass has fresh dependencies. Never carry completion across passes.
        if crate::watch::active() {
            return Ok(None);
        }
        if s.temporary.get().is_none() {
            let _ = s.temporary.set(tempfile::tempdir().map_err(failure)?);
        }
        Ok(s.temporary.get().map(|dir| dir.path().to_owned()))
    })?;
    let executable = crate::runner::workspace_binary().map_err(failure)?;
    let mut commands = Vec::new();
    for dir in selection.dirs {
        let id = format!("//{}:{task}", label(&dir));
        if stack.contains(&id) || stack.len() >= 128 {
            stack.push(id);
            return Err(RunError::DependencyCycle(stack.join(" -> ")));
        }
        let request = Request {
            args: args.clone(),
            stack: stack.clone(),
            optional: selection.wildcard,
            shared: shared.clone(),
            dependency,
        };
        let mut cmd = Command::new(&executable);
        cmd.current_dir(root.join(dir))
            .arg("--workspace-request")
            .arg(serde_json::to_string(&request).map_err(failure)?)
            .arg("--jobs")
            .arg(jobs.to_string());
        if options.rerun {
            cmd.arg("--rerun");
        }
        if options.timings {
            cmd.arg("--timings");
        }
        if options.explain {
            cmd.arg("--explain");
        }
        cmd.arg("--").arg(task);
        commands.push((id, cmd));
    }

    let mut inbox = inbox;
    let results = stream::iter(commands.into_iter().map(|(id, cmd)| {
        let input = if selection.wildcard {
            None
        } else {
            inbox.take()
        };
        async move {
            let status = Box::pin(output::run(cmd, &id, input, jobs > 1))
                .await
                .map_err(failure)?;
            match status.code() {
                Some(0) => Ok(true),
                Some(3) if selection.wildcard => Ok(false),
                _ => Err(failure(format!("{id} failed ({status})"))),
            }
        }
    }))
    .buffer_unordered(jobs)
    .collect::<Vec<_>>()
    .await;
    let mut matched = false;
    for result in results {
        matched |= result?;
    }
    if !matched {
        return Err(failure(format!("no public task matches {name}")));
    }
    Ok(())
}

fn failure(error: impl ToString) -> RunError {
    RunError::Member(error.to_string())
}

// Resolve only the declared dependencies. Never execute an action to discover tools.
pub async fn check_dependencies(
    cli: &Cli,
    report: &mut crate::doctor::Report,
    from: &Path,
    names: Vec<String>,
) -> Result<(), BaursakError> {
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = vec![(from.to_owned(), names)];
    let mut member = cli.clone();
    member.file = None;
    member.exact = true;
    while let Some((base, names)) = pending.pop() {
        for name in names {
            let (selector, task) = address(&name).expect("workspace dependency");
            let (root, selection) =
                SESSION.with(|s| (s.config.root.clone(), s.config.select(&base, selector)));
            let selection = selection?;
            let mut found = false;
            for dir in selection.dirs {
                let id = format!("//{}", label(&dir));
                if !seen.insert(format!("{id}:{task}")) {
                    found = true;
                    continue;
                }
                member.directory = root.join(dir);
                member.task = Some(task.to_owned());
                let project = match Workspace::load(&member, false).await {
                    Err(BaursakError::Run(
                        RunError::TaskNotFound { .. } | RunError::TaskIsPrivate { .. },
                    )) if selection.wildcard => continue,
                    result => result?,
                };
                found = true;
                let next = report
                    .check(&project.file, Some(project.task()?), Some(&id))
                    .await?;
                if !next.is_empty() {
                    pending.push((member.directory.clone(), next));
                }
            }
            if !found {
                return Err(failure(format!("no public task matches {name}")).into());
            }
        }
    }
    Ok(())
}

// Multiple member processes may reach the same declared dependency. Take its
// per-invocation lock only after resolving prerequisites, and only mark success.
// The defining member has already resolved aliases and applied argument defaults.
pub async fn shared_action(
    file: &crate::taskfile::Taskfile,
    name: &str,
    action: impl Future<Output = Result<Option<crate::cache::Call>, RunError>>,
) -> Result<Option<crate::cache::Call>, RunError> {
    let path = SESSION
        .try_with(|s| {
            let request = s.request.as_ref()?;
            if !request.dependency || Scope::stack().len() != 1 {
                return None;
            }
            let mut key = blake3::Hasher::new();
            key.update(file.path.as_os_str().as_encoded_bytes());
            key.update(&[0]);
            key.update(name.as_bytes());
            Some(
                request
                    .shared
                    .as_ref()?
                    .join(key.finalize().to_hex().as_str()),
            )
        })
        .ok()
        .flatten();
    let Some(path) = path else {
        return action.await;
    };

    let lock = crate::cache::lock(&path).await.map_err(failure)?;
    if lock.metadata().map_err(failure)?.len() != 0 {
        return Ok(None);
    }
    let result = action.await?;
    lock.set_len(1).map_err(failure)?;
    Ok(result)
}
