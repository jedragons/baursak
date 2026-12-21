use std::{path::PathBuf, process::ExitCode};

use clap::Parser;
use tokio::fs;

use crate::{
    errors::BaursakError,
    runner, watch,
    workspace::{self, Workspace},
};

const META_FILE: &str = include_str!("meta.lua");

#[derive(Debug, Clone, clap::Parser)]
#[command(name = "bk", version)]
pub(crate) struct Cli {
    #[arg(long, short, default_value = ".")]
    pub(crate) directory: PathBuf,

    #[arg(long, short)]
    pub(crate) file: Option<PathBuf>,

    #[command(flatten)]
    pub(crate) options: RunOptions,

    /// Watch for changes and rerun the task
    #[arg(short, long, conflicts_with_all = ["list", "dump", "definitions"])]
    pub(crate) watch: bool,

    /// List public tasks from every workspace member
    #[arg(long, requires = "list")]
    pub(crate) all: bool,

    /// Maximum concurrent projects in a workspace glob
    #[arg(short, long, default_value = "4")]
    pub(crate) jobs: std::num::NonZeroUsize,

    #[arg(long, hide = true)]
    pub(crate) workspace_request: Option<String>,

    #[arg(skip)]
    pub(crate) exact: bool,

    pub(crate) task: Option<String>,

    pub(crate) args: Vec<String>,

    #[command(flatten)]
    pub(crate) subcommand: Subcommand,
}

#[derive(clap::Args, Clone, Copy, Debug, Default)]
pub(crate) struct RunOptions {
    /// Run cached tasks and their dependencies again
    #[arg(short, long)]
    pub(crate) rerun: bool,

    /// Explain cache decisions on stderr
    #[arg(long)]
    pub(crate) explain: bool,

    /// Show task durations including dependencies on stderr
    #[arg(long)]
    pub(crate) timings: bool,
}

#[derive(clap::Args, Clone, Debug, Default)]
#[group(multiple = false)]
pub(crate) struct Subcommand {
    #[arg(long, help_heading = Self::HEADING)]
    pub(crate) list: bool,

    /// List workspace members without evaluating their taskfiles
    #[arg(long, help_heading = Self::HEADING, conflicts_with_all = ["task","watch","file"])]
    pub(crate) members: bool,

    /// Build native modules and generate LuaLS definitions
    #[arg(long, help_heading = Self::HEADING)]
    pub(crate) definitions: bool,

    #[arg(long, help_heading = Self::HEADING)]
    pub(crate) dump: bool,

    /// Check declared tools for all tasks or one task and its dependencies
    #[arg(long, help_heading = Self::HEADING, conflicts_with_all = ["watch", "rerun", "explain", "timings", "args"])]
    pub(crate) doctor: bool,
}

impl Subcommand {
    pub(crate) const HEADING: &str = "Commands";
}

pub async fn cli_main() -> ExitCode {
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
    prepare(&mut cli)?;
    if cli.subcommand.definitions {
        return write_definitions(&cli).await;
    }

    Box::pin(workspace::enter(cli, run_cli)).await
}

pub(crate) fn prepare(cli: &mut Cli) -> Result<(), BaursakError> {
    std::env::set_current_dir(&cli.directory)
        .map_err(|e| BaursakError::io(e, format!("could not cd into {:?}", cli.directory)))?;

    // Reload from the original discovery root even after entering a taskfile directory.
    cli.directory =
        std::env::current_dir().map_err(|e| BaursakError::io(e, "current directory"))?;
    if let Some(file) = &mut cli.file {
        *file = cli.directory.join(&*file);
    }

    Ok(())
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

pub(crate) async fn execute(cli: &Cli) -> Result<(), BaursakError> {
    if let Some(result) = workspace::bulk(cli).await {
        return result;
    }

    let workspace = Workspace::load(cli, false).await?;
    if cli.subcommand.doctor {
        let task = cli.task.as_ref().map(|_| workspace.task()).transpose()?;
        return crate::doctor::run(cli, &workspace.file, task).await;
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
        .map_err(crate::errors::WorkspaceError::ExecutingScript)?;

    println!("generated type definitions at {dir:?}");
    Ok(())
}

pub(crate) fn list_tasks(workspace: &Workspace) {
    println!("Available tasks:");

    let entries: Vec<_> = runner::task_info(workspace)
        .into_iter()
        .map(|task| {
            let label = if task.aliases.is_empty() {
                task.name
            } else {
                format!("{} ({})", task.name, task.aliases.join(", "))
            };
            (label, task.description)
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
