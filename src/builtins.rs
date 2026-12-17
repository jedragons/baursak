pub(crate) mod fs;
mod json;
mod sh;

use std::env;

use mlua::{Lua, Result, Table, Value, Variadic};

use crate::{
    cache::Scope,
    dotenv,
    task::{Task, TaskArgs},
    taskfile::Taskfile,
};

pub fn add_builtins(lua: &Lua, t: &Table) -> Result<()> {
    t.set("fs", fs::library(lua)?)?;
    t.set("json", json::library(lua)?)?;
    t.set("dotenv", lua.create_function(dotenv::set_default)?)?;
    t.set("task", lua.create_function(self::task)?)?;
    t.set("alias", lua.create_function(self::alias)?)?;
    t.set("sh", lua.create_async_function(sh::run)?)?;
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

async fn run(lua: Lua, (name, args): (String, Value)) -> Result<()> {
    let file = Taskfile::get(&lua);
    let result = async {
        let task = file.tasks.get(&name).ok_or_else(|| {
            mlua::Error::external(format!("task `{name}` does not exist in current context"))
        })?;
        let args = TaskArgs::from_lua(args)
            .map_err(|error| mlua::Error::external(format!("task `{name}`: {error}")))?;

        task.execute(&file, args, name)
            .await
            .map_err(mlua::Error::external)
    }
    .await;

    // Even a failed call caught by pcall makes the caller unsafe to cache.
    match result {
        Ok(call) => {
            Scope::record(call);
            Ok(())
        }
        Err(error) => {
            Scope::record(None);
            Err(error)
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
