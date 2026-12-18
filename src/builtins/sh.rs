mod options;
mod streams;

use std::{ffi::OsString, io, path::Path, process::ExitStatus, sync::Arc};

use mlua::{Error, FromLua, Lua, Result, Table, Value};
use tokio::process::Command;

use crate::{
    builtins::fs::LuaPath, dotenv::EnvironmentAdditions, shell, task, taskfile::Taskfile,
    watch::process,
};
use options::{Options, Stream};
use task::handle::{self, Inbox};

pub(super) async fn run(lua: Lua, (cmd, opts): (Value, Option<Table>)) -> Result<Value> {
    let opts = Options::parse(&lua, opts)?;
    let cwd = Taskfile::get(&lua).directory.join(&opts.cwd);
    let env = EnvironmentAdditions::current(&lua)?;
    let (program, display) = prepare(&lua, cmd, &env)?;
    let background = opts.background;
    let pipe = matches!(opts.stdin, Stream::Pipe);
    let opts = Arc::new(opts);
    let vm = lua.clone();

    let launch = move |inbox| {
        let mut command = match &program {
            Program::Shell(cmd) => shell::shell_command(cmd, &env),
            Program::Args(args) => {
                let mut command = Command::new(&args[0]);
                command.args(&args[1..]).envs(env.additions());
                command
            }
        };
        let (opts, cwd, display, lua) = (opts.clone(), cwd.clone(), display.clone(), vm.clone());
        async move {
            command.current_dir(&cwd);
            if !opts.inherit_env {
                command.env_clear();
            }
            for (name, value) in &opts.env {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }

            task::CURRENT
                .try_with(|task| crate::workspace::output::echo(task, &display))
                .unwrap_or_else(|_| println!("$ {display}"));

            let mut result = Outcome::default();
            match result.execute(command, &cwd, &opts, inbox).await {
                Ok(status) => result.exited(status),
                Err(error) => result.error = Some(error.to_string()),
            }

            if opts.check
                && let Some(message) = &result.error
            {
                return Err(Error::external(format!("command {display:?} {message}")));
            }

            result.into_table(&lua).map(Value::Table)
        }
    };

    if background {
        let child = handle::start(pipe, move |inbox| Box::pin(launch(inbox)));
        tokio::task::yield_now().await;
        return lua.create_userdata(child).map(Value::UserData);
    }

    launch(None).await
}

enum Program {
    Shell(String),
    Args(Vec<OsString>),
}

fn prepare(lua: &Lua, cmd: Value, env: &EnvironmentAdditions) -> Result<(Program, String)> {
    match cmd {
        Value::String(s) => {
            let cmd = s.to_str()?;
            if cmd.contains('\0') {
                return Err(Error::runtime("sh: command contains NUL"));
            }
            Ok((Program::Shell(cmd.to_owned()), env.display(&cmd).to_owned()))
        }
        Value::Table(table) => {
            let args = command_args(lua, table)?;
            let Some(_) = args.split_first().filter(|(p, _)| !p.is_empty()) else {
                return Err(Error::runtime("sh: expected a program name"));
            };

            let display = shlex::try_join(
                args.iter()
                    .map(|arg| env.display(arg.to_str().unwrap_or("[non-UTF8]"))),
            )
            .map_err(|_| Error::runtime("sh: argument contains NUL"))?;

            Ok((Program::Args(args), display))
        }
        _ => Err(Error::runtime(
            "sh: expected a command string or argument list",
        )),
    }
}

fn command_args(lua: &Lua, table: Table) -> Result<Vec<OsString>> {
    let mut args = Vec::new();

    for entry in table.sequence_values::<Value>() {
        let arg = match entry? {
            Value::String(s) if s.as_bytes().contains(&0) => {
                return Err(Error::runtime("sh: argument contains NUL"));
            }
            Value::String(s) => OsString::from_lua(Value::String(s), lua)?,
            Value::UserData(data) => data.borrow::<LuaPath>()?.0.clone().into_os_string(),
            _ => return Err(Error::runtime("sh: expected string or Path arguments")),
        };
        args.push(arg);
    }

    if args.len() != table.pairs::<Value, Value>().count() {
        return Err(Error::runtime(
            "sh: expected an argument list without gaps or named fields",
        ));
    }
    Ok(args)
}

#[derive(Default)]
struct Outcome {
    code: Option<i32>,
    stdout: Option<Vec<u8>>,
    stderr: Option<Vec<u8>>,
    error: Option<String>,
    timed_out: bool,
}

impl Outcome {
    async fn execute(
        &mut self,
        mut command: Command,
        cwd: &Path,
        opts: &Options,
        inbox: Option<Inbox>,
    ) -> io::Result<ExitStatus> {
        let pipes = streams::configure(&mut command, cwd, opts)?;
        let mut child = process::spawn_command(command, opts.timeout.is_some())?;
        let stdin = child.stdin.take();
        let stdout = pipes.merged.or_else(|| child.stdout.take());
        let stderr = child.stderr.take();

        let drain = async {
            // Drain both outputs while writing input. Waiting first can deadlock
            // as soon as the child fills either pipe.
            tokio::try_join!(
                streams::read(stdout, pipes.stdout_file, &mut self.stdout),
                streams::read(stderr, pipes.stderr_file, &mut self.stderr),
            )?;
            child.wait().await
        };
        let run = async {
            if let Some(inbox) = inbox {
                tokio::pin!(drain);
                tokio::select! {
                    result = &mut drain => result,
                    () = handle::forward(inbox, stdin.unwrap()) => drain.await,
                }
            } else {
                let (status, ()) =
                    tokio::try_join!(drain, streams::write(stdin, opts.input.as_deref()))?;
                Ok(status)
            }
        };

        let result = match opts.timeout {
            None => run.await,
            Some(limit) => match tokio::time::timeout(limit, run).await {
                Ok(result) => result,
                Err(_) => {
                    self.timed_out = true;
                    Err(io::Error::other(format!(
                        "timed out after {}s",
                        limit.as_secs_f64()
                    )))
                }
            },
        };

        if result.is_err() {
            child.terminate().await?;
        }
        result
    }

    fn exited(&mut self, status: ExitStatus) {
        self.code = status.code();
        if !status.success() {
            self.error = Some(match self.code {
                Some(code) => format!("exited with non-zero exit code {code}"),
                None => format!("terminated by {status}"),
            });
        }
    }

    fn into_table(self, lua: &Lua) -> Result<Table> {
        let result = lua.create_table()?;
        result.set("ok", self.error.is_none())?;
        result.set("code", self.code)?;
        result.set("timed_out", self.timed_out)?;
        result.set("error", self.error)?;

        if let Some(bytes) = self.stdout {
            result.set("stdout", lua.create_string(bytes)?)?;
        }
        if let Some(bytes) = self.stderr {
            result.set("stderr", lua.create_string(bytes)?)?;
        }
        Ok(result)
    }
}
