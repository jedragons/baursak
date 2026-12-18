pub(crate) mod fs;
mod json;
mod sh;

use std::env;

use mlua::{Lua, LuaSerdeExt, MultiValue, Result, Table, Value, Variadic};

use crate::{
    cache::Scope,
    dotenv,
    task::{Task, TaskArgs, handle},
    taskfile::Taskfile,
};

pub fn add_builtins(lua: &Lua, t: &Table) -> Result<()> {
    t.set("fs", fs::library(lua)?)?;
    t.set("json", json::library(lua)?)?;
    t.set("dotenv", lua.create_function(dotenv::set_default)?)?;
    t.set("tool", lua.create_function(crate::doctor::declare)?)?;
    t.set("task", lua.create_function(self::task)?)?;
    t.set("alias", lua.create_function(self::alias)?)?;
    t.set("sh", lua.create_async_function(sh::run)?)?;
    t.set("receive", lua.create_async_function(handle::receive)?)?;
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
    let task = Task::from_lua(task, lua, name, doc_comment)?;
    taskfile.tasks.insert(task);
    Ok(())
}

fn alias(lua: &Lua, (name, target): (String, String)) -> Result<()> {
    let taskfile = Taskfile::get(lua);
    let doc_comment = doc_comment_for_caller(lua, &taskfile);
    let task = Task::new_alias(name, target, doc_comment)?;
    taskfile.tasks.insert(task);
    Ok(())
}

async fn run(
    lua: Lua,
    (name, args, options): (String, Value, Option<Table>),
) -> Result<MultiValue> {
    let slot = Scope::reserve();
    let mut background = false;
    if let Some(options) = options {
        for pair in options.pairs::<String, Value>() {
            let (key, value) = pair?;
            if key != "async" {
                return Err(mlua::Error::runtime(format!("run: unknown option '{key}'")));
            }
            background = lua.from_value(value)?;
        }
    }

    let file = Taskfile::get(&lua);
    let task = file.tasks.get(&name).ok_or_else(|| {
        mlua::Error::external(format!("task `{name}` does not exist in current context"))
    })?;
    let args = TaskArgs::from_lua(args)
        .map_err(|error| mlua::Error::external(format!("task `{name}`: {error}")))?;

    if background {
        let child = handle::start(true, move |inbox| {
            let (task, file, args, name, slot) = (
                task.clone(),
                file.clone(),
                args.clone(),
                name.clone(),
                slot.clone(),
            );
            Box::pin(async move {
                let call = task
                    .execute_with_inbox(&file, args, name, inbox)
                    .await
                    .map_err(mlua::Error::external)?;
                let _ = slot.set(call);
                Ok(Value::Nil)
            })
        });
        tokio::task::yield_now().await;
        return Ok(MultiValue::from_vec(vec![Value::UserData(
            lua.create_userdata(child)?,
        )]));
    }

    let call = task
        .execute(&file, args, name)
        .await
        .map_err(mlua::Error::external)?;
    let _ = slot.set(call);
    Ok(MultiValue::new())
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
