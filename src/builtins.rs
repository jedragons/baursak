use std::env;

use mlua::{Lua, LuaSerdeExt, Result, Table, Value, Variadic};
use serde::Deserialize;

use crate::{
    dotenv::{self, EnvironmentAdditions},
    shell,
    task::{Task, TaskArgs},
    taskfile::Taskfile,
};

pub fn add_builtins(lua: &Lua, t: &Table) -> Result<()> {
    t.set("dotenv", lua.create_function(dotenv::set_default)?)?;
    t.set("task", lua.create_function(self::task)?)?;
    t.set("alias", lua.create_function(self::alias)?)?;
    t.set("sh", lua.create_async_function(self::sh)?)?;
    t.set("run", lua.create_async_function(self::run)?)?;
    t.set("is_plat", lua.create_function(self::is_plat)?)?;
    t.set("has_cmd", lua.create_function(self::has_cmd)?)?;
    t.set("assert_cmd", lua.create_function(self::assert_cmd)?)?;
    Ok(())
}

fn doc_comment_for_caller(lua: &Lua, taskfile: &Taskfile) -> Option<String> {
    lua.inspect_stack(1, |debug| {
        let line = debug.current_line()?;
        let source = debug.source().source?.into_owned();
        Some((source, line))
    })
    .flatten()
    .and_then(|(source, line)| taskfile.doc_comment_at(&source, line))
}

fn task(lua: &Lua, (name, task): (String, Value)) -> Result<()> {
    let taskfile = Taskfile::get(lua);
    let doc_comment = doc_comment_for_caller(lua, &taskfile);
    let task = Task::from_lua(task, lua, name, taskfile.directory.clone(), doc_comment)?;
    taskfile.tasks.insert(task);
    Ok(())
}

fn alias(lua: &Lua, (name, target): (String, String)) -> Result<()> {
    let taskfile = Taskfile::get(lua);
    let doc_comment = doc_comment_for_caller(lua, &taskfile);
    let task = Task::new_alias(name, target, taskfile.directory.clone(), doc_comment)?;
    taskfile.tasks.insert(task);
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LuaCommand {
    String(String),
    Table(Vec<String>),
}

async fn sh(lua: Lua, cmd: Value) -> Result<()> {
    let cmd: LuaCommand = lua.from_value(cmd)?;
    let taskfile = Taskfile::get(&lua);
    let cwd = taskfile.working_dir(&lua);
    let quiet = taskfile.current_task(&lua).is_some_and(|t| t.quiet);
    let env = EnvironmentAdditions::current(&lua)?;
    let string_cmd;

    let code = match cmd {
        LuaCommand::String(cmd) => {
            string_cmd = env.display(&cmd).to_owned();
            if !quiet {
                println!("$ {string_cmd}");
            }
            shell::run_cmd(&cmd, &cwd, &env).await?
        }
        LuaCommand::Table(table) => {
            string_cmd = shlex::try_join(table.iter().map(|arg| env.display(arg)))
                .map_err(|_| mlua::Error::external("Could not execute command with NUL bytes"))?;

            let Some((program, args)) = table.split_first() else {
                return Err(mlua::Error::external("Could not execute empty command"));
            };

            if !quiet {
                println!("$ {string_cmd}");
            }
            shell::run_program(program, args, &cwd, &env).await?
        }
    };

    if code != 0 {
        return Err(mlua::Error::external(format!(
            "command {string_cmd:?} exited with non-zero exit code {code}"
        )));
    }

    Ok(())
}

async fn run(lua: Lua, (name, args): (String, Value)) -> Result<()> {
    let tasks = Taskfile::get(&lua).tasks.clone();

    let Some(task) = tasks.get(&name) else {
        crate::cache::Scope::record(None);
        return Err(mlua::Error::external(format!(
            "task `{name}` does not exist in current context"
        )));
    };
    let args = TaskArgs::from_lua(args).map_err(|error| {
        crate::cache::Scope::record(None);
        mlua::Error::external(format!("task `{name}`: {error}"))
    })?;
    let result = task.execute(lua, tasks, args, name).await;
    match result {
        Ok(call) => {
            crate::cache::Scope::record(call);
            Ok(())
        }
        Err(error) => {
            crate::cache::Scope::record(None);
            Err(mlua::Error::external(error))
        }
    }
}

fn is_plat(_lua: &Lua, platforms: Variadic<String>) -> Result<bool> {
    let mut result = false;

    for p in platforms.iter() {
        result |= match p.as_str() {
            "unix" => cfg!(unix),
            "windows" => cfg!(windows),
            "linux" => cfg!(target_os = "linux") || cfg!(target_os = "android"),
            "macos" => cfg!(target_os = "macos"),
            "bsd" => cfg!(any(
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly",
            )),
            "freebsd" => cfg!(target_os = "freebsd"),
            "openbsd" => cfg!(target_os = "openbsd"),
            "netbsd" => cfg!(target_os = "netbsd"),
            "dragonfly" => cfg!(target_os = "dragonfly"),
            "termux" => {
                cfg!(target_os = "android")
                    && (env::var("TERMUX_VERSION").is_ok()
                        || env::var("PREFIX")
                            .unwrap_or_default()
                            .contains("com.termux"))
            }
            "android" => cfg!(target_os = "android"),
            "solaris" => cfg!(target_os = "solaris"),
            "illumos" => cfg!(target_os = "illumos"),
            "cygwin" => cfg!(target_os = "cygwin"),
            "haiku" => cfg!(target_os = "haiku"),
            "aix" => cfg!(target_os = "aix"),
            "hurd" => cfg!(target_os = "hurd"),
            "redox" => cfg!(target_os = "redox"),
            "nto" => cfg!(target_os = "nto"),
            _ => return Err(mlua::Error::external(format!("Unknown platform {p}"))),
        };
    }

    Ok(result)
}

fn has_cmd(_lua: &Lua, cmds: Variadic<String>) -> Result<bool> {
    Ok(cmds.into_iter().all(|cmd| which::which(cmd).is_ok()))
}

fn assert_cmd(_lua: &Lua, cmds: Variadic<String>) -> Result<()> {
    let not_available: Vec<_> = cmds
        .into_iter()
        .filter(|cmd| which::which(cmd).is_err())
        .collect();

    if not_available.is_empty() {
        Ok(())
    } else {
        Err(mlua::Error::external(format!(
            "Commands are not available: {}",
            not_available.join(",")
        )))
    }
}
