// TODO: report syntax error better

use std::{path::PathBuf, process::ExitCode};

use clap::Parser;
use tokio::fs;

use crate::{errors::BaursakError, task::TaskAction, workspace::Workspace};

mod builtins;
mod cache;
mod dotenv;
mod errors;
mod shell;
mod stdlib;
mod task;
mod taskfile;
mod watch;
mod workspace;

const META_FILE: &str = include_str!("meta.lua");

#[derive(Debug, clap::Parser)]
struct Cli {
    #[arg(long, short, default_value = ".")]
    directory: PathBuf,

    #[arg(long, short)]
    file: Option<PathBuf>,

    /// Run cached tasks and their dependencies again
    #[arg(short, long)]
    rerun: bool,

    /// Watch for changes and rerun the task
    #[arg(short, long, conflicts_with_all = ["list", "dump", "definitions"])]
    watch: bool,

    #[arg()]
    task: Option<String>,

    #[arg()]
    args: Vec<String>,

    #[command(flatten)]
    subcommand: Subcommand,
}

#[derive(clap::Args, Debug, Default)]
#[group(multiple = false)]
struct Subcommand {
    #[arg(long, help_heading = Self::HEADING)]
    list: bool,

    #[arg(long, help_heading = Self::HEADING)]
    definitions: bool,

    #[arg(long, help_heading = Self::HEADING)]
    dump: bool,
}

impl Subcommand {
    pub(crate) const HEADING: &str = "Commands";
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_main().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run_main() -> Result<(), BaursakError> {
    let cli = Cli::parse();

    std::env::set_current_dir(&cli.directory)
        .map_err(|e| BaursakError::io(e, format!("could not cd into {:?}", cli.directory)))?;

    if cli.watch {
        return watch::run(&cli).await;
    }

    if cli.subcommand.dump {
        let contents = Workspace::read_current_file(cli.file.as_deref()).await?;
        print!("{contents}");
        return Ok(());
    }

    let workspace = match cli.file {
        Some(file) => Workspace::load_from_file(file, cli.rerun).await?,
        None => Workspace::load(cli.rerun).await?,
    };

    if cli.subcommand.list {
        println!("Available tasks:");
        let entries: Vec<(String, Option<String>)> = workspace
            .tasktree
            .first()
            .expect("Workspace should be loaded with at least one taskfile")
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
    } else if cli.subcommand.definitions {
        let dir = PathBuf::from("meta");
        fs::create_dir_all(&dir)
            .await
            .map_err(|e| BaursakError::io(e, format!("could not create directory {dir:?}")))?;

        let path = dir.join("baursak.lua");
        fs::write(&path, META_FILE)
            .await
            .map_err(|e| BaursakError::io(e, format!("could not write {path:?}")))?;

        // TODO: print the absolute path; "meta" is relative to the config's directory, not the directory bk was run from
        println!("generated type definitions at {dir:?}");
    } else {
        workspace.run(cli.task.as_deref(), &cli.args).await?;
    }

    Ok(())
}
