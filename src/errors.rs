use std::{io, path::PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum BaursakError {
    #[error("no matching task")]
    NoMatch,

    #[error("\n  {passed} passed, {failed} failed")]
    Doctor { passed: usize, failed: usize },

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
    #[error("workspace: {0}")]
    Config(String),

    #[error("could not read current working directory: {0}")]
    GetCurrentDir(io::Error),

    #[error("could not enter taskfile directory {1:?}: {0}")]
    EnterDirectory(io::Error, PathBuf),

    #[error("watch reload requires a different working directory")]
    LiveDirectoryChange,

    #[error("native build {1:?} failed: {0}")]
    NativeBuild(#[source] Box<RunError>, PathBuf),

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

    #[error("{}", lua_message(.0))]
    ExecutingScript(mlua::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("workspace: {0}")]
    Member(String),

    #[error("restart requested (exit code {0})")]
    Restart(i32),

    #[error("running task `{task}`: {message}")]
    Arguments { task: String, message: String },

    #[error("running task `{task}`: {error}")]
    Dotenv { task: String, error: io::Error },

    #[error("running task `{task}`: {0}", lua_message(.error))]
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

fn lua_message(mut error: &mlua::Error) -> String {
    let mut message = String::new();
    let mut callers = Vec::new();

    while let mlua::Error::CallbackError { traceback, cause } = error {
        let mlua::Error::ExternalError(source) = cause.as_ref() else {
            break;
        };

        let Some(RunError::Lua { task, error: inner }) = source.downcast_ref::<RunError>() else {
            break;
        };

        let Some(frames) = traceback.strip_prefix("stack traceback:\n") else {
            break;
        };

        message.push_str(&format!("running task `{task}`: "));
        callers.push(frames);
        error = inner;
    }

    message.push_str(&error.to_string());
    if !callers.is_empty() && !message.contains("\nstack traceback:\n") {
        message.push_str("\nstack traceback:");
    }

    for frames in callers.into_iter().rev() {
        let skip_c_poll = match frames.lines().nth(1) {
            Some(line) if line.starts_with("\t__mlua_async_poll:") => 2,
            _ => 0,
        };

        for frame in frames.lines().skip(skip_c_poll) {
            if !message.ends_with('\n') {
                message.push('\n');
            }
            message.push_str(frame);
        }
    }

    message
}
