// TODO: report syntax error better

use std::{
    path::PathBuf,
    process::{ExitCode, Termination},
};

use clap::Parser;
use tokio::fs;

use crate::{errors::BaursakError, task::TaskAction, workspace::Workspace};

mod builtins;
mod errors;
mod shell;
mod stdlib;
mod task;
mod taskfile;
mod workspace;

const META_FILE: &str = include_str!("meta.lua");

#[derive(Debug, clap::Parser)]
struct Cli {
    #[arg(long, short, default_value = ".")]
    directory: PathBuf,

    #[arg(long, short)]
    file: Option<PathBuf>,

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
            error.report()
        }
    }
}

async fn run_main() -> Result<(), BaursakError> {
    let cli = Cli::parse();

    std::env::set_current_dir(&cli.directory).map_err(|e| {
        BaursakError::from_io(e, &format!("error: could not cd into {:?}", cli.directory))
    })?;

    if cli.subcommand.dump {
        let contents = Workspace::read_current_file(cli.file.as_deref())
            .await
            .map_err(BaursakError::from_workspace)?;
        print!("{contents}");
        return Ok(());
    }

    let workspace = match cli.file {
        Some(file) => Workspace::load_from_file(file).await,
        None => Workspace::load().await,
    }
    .map_err(BaursakError::from_workspace)?;

    if cli.subcommand.list {
        println!("Available tasks:");
        let entries: Vec<(String, Option<String>)> = workspace
            .tasktree
            .first()
            .expect("Workspace should be loaded with at least one taskfile")
            .tasks()
            .clone()
            .into_iter()
            .filter(|t| !t.private)
            .map(|task| {
                let label = if task.aliases.is_empty() {
                    task.id.name.clone()
                } else {
                    format!("{} ({})", task.id.name, task.aliases.join(", "))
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
                Some(description) => {
                    println!("  {label:<max_label_len$}  # {description}");
                }
                None => {
                    println!("  {label}");
                }
            }
        }
    } else if cli.subcommand.definitions {
        let dir = PathBuf::from("meta");
        fs::create_dir_all(&dir).await.map_err(|e| {
            BaursakError::from_io(e, &format!("error: could not create directory {dir:?}"))
        })?;

        let path = dir.join("baursak.lua");
        fs::write(&path, META_FILE)
            .await
            .map_err(|e| BaursakError::from_io(e, &format!("error: could not write {path:?}")))?;

        // TODO: print the absolute path; "meta" is relative to the config's directory, not the directory bk was run from
        println!("generated type definitions at {dir:?}");
    } else {
        workspace
            .run(cli.task.as_deref(), &cli.args)
            .await
            .map_err(BaursakError::from_run)?;
    }

    Ok(())
}
