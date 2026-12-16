use std::{io, path::PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum BaursakError {
    #[error("error: {message}: {source}")]
    Io {
        message: String,
        #[source]
        source: io::Error,
    },

    #[error("error: {0}")]
    Workspace(#[from] WorkspaceError),

    #[error("error: {0}")]
    Run(#[from] RunError),
}

impl BaursakError {
    pub fn io(source: io::Error, message: impl Into<String>) -> Self {
        Self::Io {
            message: message.into(),
            source,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("could not read current working directory: {0}")]
    GetCurrentDir(io::Error),

    #[error("no task file found")]
    NoTaskFileFound,

    #[error("{0:?} is a directory")]
    TaskFileIsDir(PathBuf),

    #[error("could not create Lua environment: {0:#}")]
    CreatingLuaEnvironment(mlua::Error),

    #[error("{0:?} does not exist")]
    SpecifiedScriptDoesNotExist(PathBuf),

    #[error("could not read task file {1:?}: {0}")]
    ReadingScript(io::Error, PathBuf),

    #[error("{0:#}")]
    ExecutingScript(mlua::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("running task `{task}`: {message}")]
    Arguments { task: String, message: String },

    #[error("running task `{task}`: {error:#}")]
    Lua { task: String, error: mlua::Error },

    #[error("running task `{task}`: task `{search}` does not exist in current context")]
    DependencyNotFound { task: String, search: String },

    #[error("dependency cycle detected: {0}")]
    DependencyCycle(String),

    #[error("running task `{task}`: alias target `{target}` does not exist in current context")]
    AliasNotFound { task: String, target: String },

    #[error("running task `{task}`: alias cycle detected: {cycle}")]
    AliasCycle { task: String, cycle: String },

    #[error("task `{task}` does not exist in current context")]
    TaskNotFound { task: String },

    #[error("task `{task}` is private")]
    TaskIsPrivate { task: String },

    #[error("running task `{task}`: could not spawn shell command {command:?}: {error}")]
    Shell {
        task: String,
        error: io::Error,
        command: String,
    },

    #[error("running task `{task}`: command {command:?} exited with non-zero exit code {code}")]
    ExitCode {
        task: String,
        code: i32,
        command: String,
    },

    #[error(
        "running task `{task}`: could not substitute variables in command {command:?}: {error}"
    )]
    SubstitutionError {
        task: String,
        error: subst::Error,
        command: String,
    },

    #[error("running task `{task}`: cache error: {error}")]
    Cache { task: String, error: io::Error },

    #[error("there are no tasks defined")]
    NoTasksDefined,
}
