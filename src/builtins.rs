use std::{collections::HashMap, env};

use anyhow::anyhow;
use mlua::{Lua, LuaSerdeExt, Result, Table, Value, Variadic};
use serde::Deserialize;

use crate::{
    shell,
    task::{Task, TaskId},
    taskfile::Taskfile,
};

pub fn add_builtins(lua: &Lua, t: &Table) -> Result<()> {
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
    let tasks = taskfile.tasks();
    let directory = taskfile.directory.clone();
    let doc_comment = doc_comment_for_caller(lua, &taskfile);
    let id = TaskId::new(name);
    let task = Task::from_lua(task, lua, id, directory, doc_comment)?;
    tasks.insert(task);
    Ok(())
}

fn alias(lua: &Lua, (name, target): (String, String)) -> Result<()> {
    let taskfile = Taskfile::get(lua);
    let tasks = taskfile.tasks();
    let directory = taskfile.directory.clone();
    let doc_comment = doc_comment_for_caller(lua, &taskfile);
    let id = TaskId::new(name);
    let task = Task::new_alias(id, target, directory, doc_comment)?;
    tasks.insert(task);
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
    let string_cmd;

    let code = match cmd {
        LuaCommand::String(cmd) => {
            string_cmd = cmd;
            if !quiet {
                println!("$ {string_cmd}");
            }
            shell::run_cmd(&string_cmd, &cwd).await?
        }
        LuaCommand::Table(table) => {
            string_cmd = shlex::try_join(table.iter().map(|s| s.as_str()))
                .map_err(|_| mlua::Error::external("Could not execute command with NUL bytes"))?;

            let (program, args) = table
                .split_at_checked(1)
                .ok_or_else(|| mlua::Error::external("Could not execute empty command"))?;

            if !quiet {
                println!("$ {string_cmd}");
            }
            shell::run_program(&program[0], args, &cwd).await?
        }
    };

    if code != 0 {
        let msg = format!("command {string_cmd:?} exited with non-zero exit code {code}");
        return Err(mlua::Error::external(msg));
    }

    Ok(())
}

async fn run(lua: Lua, (name, args): (String, Option<HashMap<String, String>>)) -> Result<()> {
    let taskfile = Taskfile::get(&lua);
    let tasks = taskfile.tasks().clone();

    tasks
        .get(&TaskId::new(name.clone()))
        .ok_or_else(|| {
            mlua::Error::external(format!("task `{name}` does not exist in current context"))
        })?
        .run(lua, tasks, args.unwrap_or_default())
        .await
        // TODO: a failure in the inner task is reported under the name of the outer task that called `run()`
        .map_err(mlua::Error::external)?;

    Ok(())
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
            _ => return Err(anyhow::anyhow!("Unknown platform {p}").into()),
        };
    }

    Ok(result)
}

fn has_cmd(_lua: &Lua, cmds: Variadic<String>) -> Result<bool> {
    let mut result = true;
    for cmd in cmds {
        result &= which::which(cmd).is_ok();
    }
    Ok(result)
}

fn assert_cmd(_lua: &Lua, cmds: Variadic<String>) -> Result<()> {
    let mut not_available = Vec::new();
    for cmd in cmds {
        if which::which(&cmd).is_err() {
            not_available.push(cmd);
        }
    }

    if not_available.is_empty() {
        Ok(())
    } else {
        Err(anyhow!("Commands are not available: {}", not_available.join(",")).into())
    }
}
