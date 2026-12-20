// TODO: report syntax error better

use std::{path::PathBuf, process::ExitCode};

use clap::Parser;
use tokio::fs;

use crate::{errors::BaursakError, task::TaskAction, workspace::Workspace};

mod builtins;
mod cache;
mod doctor;
mod dotenv;
mod errors;
mod shell;
mod stdlib;
mod task;
mod taskfile;
mod watch;
mod workspace;

const META_FILE: &str = include_str!("meta.lua");

#[derive(Debug, Clone, clap::Parser)]
struct Cli {
    #[arg(long, short, default_value = ".")]
    directory: PathBuf,

    #[arg(long, short)]
    file: Option<PathBuf>,

    #[command(flatten)]
    options: RunOptions,

    /// Watch for changes and rerun the task
    #[arg(short, long, conflicts_with_all = ["list", "dump", "definitions"])]
    watch: bool,

    /// List public tasks from every workspace member
    #[arg(long, requires = "list")]
    all: bool,

    /// Maximum concurrent projects in a workspace glob
    #[arg(short, long, default_value = "4")]
    jobs: std::num::NonZeroUsize,

    #[arg(long, hide = true)]
    workspace_request: Option<String>,

    #[arg(skip)]
    exact: bool,

    task: Option<String>,

    args: Vec<String>,

    #[command(flatten)]
    subcommand: Subcommand,
}

#[derive(clap::Args, Clone, Copy, Debug)]
struct RunOptions {
    /// Run cached tasks and their dependencies again
    #[arg(short, long)]
    rerun: bool,

    /// Explain cache decisions on stderr
    #[arg(long)]
    explain: bool,

    /// Show task durations including dependencies on stderr
    #[arg(long)]
    timings: bool,
}

#[derive(clap::Args, Clone, Debug, Default)]
#[group(multiple = false)]
struct Subcommand {
    #[arg(long, help_heading = Self::HEADING)]
    list: bool,

    /// List workspace members without evaluating their taskfiles
    #[arg(long, help_heading = Self::HEADING, conflicts_with_all = ["task","watch","file"])]
    members: bool,

    /// Build native modules and generate LuaLS definitions
    #[arg(long, help_heading = Self::HEADING)]
    definitions: bool,

    #[arg(long, help_heading = Self::HEADING)]
    dump: bool,

    /// Check declared tools for all tasks or one task and its dependencies
    #[arg(long, help_heading = Self::HEADING, conflicts_with_all = ["watch", "rerun", "explain", "timings", "args"])]
    doctor: bool,
}

impl Subcommand {
    pub(crate) const HEADING: &str = "Commands";
}

#[tokio::main]
async fn main() -> ExitCode {
    let cleanup = watch::process::Cleanup::default();
    let result = watch::process::CLEANUP
        .scope(cleanup.clone(), run_main())
        .await;
    if let Err(error) = cleanup.wait().await {
        eprintln!("error reaping children: {error}");
        return ExitCode::FAILURE;
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(BaursakError::NoMatch) => ExitCode::from(3),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run_main() -> Result<(), BaursakError> {
    let mut cli = Cli::parse();

    std::env::set_current_dir(&cli.directory)
        .map_err(|e| BaursakError::io(e, format!("could not cd into {:?}", cli.directory)))?;

    // Reload from the original discovery root even after entering a taskfile directory.
    cli.directory =
        std::env::current_dir().map_err(|e| BaursakError::io(e, "current directory"))?;
    if let Some(file) = &mut cli.file {
        *file = cli.directory.join(&*file);
    }

    if cli.subcommand.definitions {
        return write_definitions(&cli).await;
    }

    Box::pin(workspace::enter(cli)).await
}

async fn run_cli(cli: &Cli) -> Result<(), BaursakError> {
    if cli.watch {
        return Box::pin(watch::run(cli)).await;
    }

    if cli.subcommand.dump {
        print!("{}", Workspace::read_current_file(cli).await?);
        return Ok(());
    }

    tokio::select! {
        biased;
        signal = tokio::signal::ctrl_c() => {
            signal.map_err(|error| BaursakError::io(error, "Ctrl+C"))?;
            Err(BaursakError::io(std::io::ErrorKind::Interrupted.into(), "interrupted"))
        }
        result = Box::pin(execute(cli)) => result,
    }
}

async fn execute(cli: &Cli) -> Result<(), BaursakError> {
    if let Some(result) = workspace::bulk(cli).await {
        return result;
    }

    let workspace = Workspace::load(cli, false).await?;
    if cli.subcommand.doctor {
        let task = cli.task.as_ref().map(|_| workspace.task()).transpose()?;
        return doctor::run(cli, &workspace.file, task).await;
    }

    if cli.subcommand.list {
        list_tasks(&workspace);
    } else {
        workspace.run(&cli.args).await?;
    }

    Ok(())
}

async fn write_definitions(cli: &Cli) -> Result<(), BaursakError> {
    let cpath = workspace::prepare_definitions(cli).await?;
    let dir = PathBuf::from("meta");
    fs::create_dir_all(&dir)
        .await
        .map_err(|e| BaursakError::io(e, format!("could not create directory {dir:?}")))?;

    let path = dir.join("baursak.lua");
    fs::write(&path, META_FILE)
        .await
        .map_err(|e| BaursakError::io(e, format!("could not write {path:?}")))?;

    crate::taskfile::native::write_definitions(&dir, &cpath)
        .map_err(errors::WorkspaceError::ExecutingScript)?;

    println!("generated type definitions at {dir:?}");
    Ok(())
}

fn list_tasks(workspace: &Workspace) {
    println!("Available tasks:");

    let entries: Vec<(String, Option<String>)> = workspace
        .file
        .tasks
        .public_tasks()
        .into_iter()
        .map(|task| {
            let label = if task.aliases.is_empty() {
                task.name.clone()
            } else {
                format!("{} ({})", task.name, task.aliases.join(", "))
            };

            let description = task.description.clone().or_else(|| match &task.run {
                TaskAction::Alias(target) => Some(format!("alias for {target}")),
                _ => None,
            });

            (label, description)
        })
        .collect();

    let max_label_len = entries
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0);

    for (label, description) in entries {
        match description {
            Some(description) => println!("  {label:<max_label_len$}  # {description}"),
            None => println!("  {label}"),
        }
    }
}
