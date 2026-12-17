mod options;
mod streams;

use std::{ffi::OsString, io, path::Path, process::ExitStatus};

use mlua::{Error, FromLua, Lua, Result, Table, Value};
use tokio::process::Command;

use crate::{
    builtins::fs::LuaPath, dotenv::EnvironmentAdditions, shell, task, taskfile::Taskfile,
    watch::process,
};
use options::Options;

pub(super) async fn run(lua: Lua, (cmd, opts): (Value, Option<Table>)) -> Result<Table> {
    let opts = Options::parse(&lua, opts)?;
    let cwd = Taskfile::get(&lua).working_dir().join(&opts.cwd);
    let env = EnvironmentAdditions::current(&lua)?;
    let (mut command, display) = prepare(&lua, cmd, &env)?;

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

    if !task::CURRENT.try_with(|t| t.quiet).unwrap_or(false) {
        println!("$ {display}");
    }

    let mut result = Outcome::default();
    match result.execute(command, &cwd, &opts).await {
        Ok(status) => result.exited(status),
        Err(error) => result.error = Some(error.to_string()),
    }

    if opts.check
        && let Some(message) = &result.error
    {
        return Err(Error::external(format!("command {display:?} {message}")));
    }

    result.into_table(&lua)
}

fn prepare(lua: &Lua, cmd: Value, env: &EnvironmentAdditions) -> Result<(Command, String)> {
    match cmd {
        Value::String(s) => {
            let cmd = s.to_str()?;
            if cmd.contains('\0') {
                return Err(Error::runtime("sh: command contains NUL"));
            }
            Ok((
                shell::shell_command(&cmd, env),
                env.display(&cmd).to_owned(),
            ))
        }
        Value::Table(table) => {
            let args = command_args(lua, table)?;
            let Some((program, rest)) = args.split_first().filter(|(p, _)| !p.is_empty()) else {
                return Err(Error::runtime("sh: expected a program name"));
            };

            let display = shlex::try_join(
                args.iter()
                    .map(|arg| env.display(arg.to_str().unwrap_or("[non-UTF8]"))),
            )
            .map_err(|_| Error::runtime("sh: argument contains NUL"))?;

            let mut command = Command::new(program);
            command.args(rest).envs(env.additions());
            Ok((command, display))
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
    ) -> io::Result<ExitStatus> {
        let pipes = streams::configure(&mut command, cwd, opts)?;
        let mut child = process::spawn_command(command, opts.timeout.is_some())?;
        let stdin = child.stdin.take();
        let stdout = pipes.merged.or_else(|| child.stdout.take());
        let stderr = child.stderr.take();

        let run = async {
            // Drain both outputs while writing input. Waiting first can deadlock
            // as soon as the child fills either pipe.
            tokio::try_join!(
                streams::write(stdin, opts.input.as_deref()),
                streams::read(stdout, pipes.stdout_file, &mut self.stdout),
                streams::read(stderr, pipes.stderr_file, &mut self.stderr),
            )?;
            child.wait().await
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
