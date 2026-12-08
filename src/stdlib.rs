use std::path::{Path, PathBuf};

use mlua::{Function, Lua, LuaString, MultiValue, Result, Table, Value};

use crate::taskfile::Taskfile;

mod process;

const IO_FUNCTIONS: &[(&str, &[usize])] = &[
    ("open", &[0]),
    ("lines", &[0]),
    ("input", &[0]),
    ("output", &[0]),
];

const OS_FUNCTIONS: &[(&str, &[usize])] = &[("remove", &[0]), ("rename", &[0, 1])];

pub fn wrap_stdlib(lua: &Lua) -> Result<()> {
    let globals = lua.globals();
    wrap_library(lua, &globals, "io", IO_FUNCTIONS)?;
    wrap_library(lua, &globals, "os", OS_FUNCTIONS)?;
    process::wrap(lua, &globals)?;
    Ok(())
}

fn wrap_library(
    lua: &Lua,
    globals: &Table,
    name: &str,
    functions: &'static [(&'static str, &'static [usize])],
) -> Result<()> {
    let Some(library) = globals.get::<Option<Table>>(name)? else {
        return Ok(());
    };

    for &(function, path_args) in functions {
        if let Some(original) = library.get::<Option<Function>>(function)? {
            library.set(function, wrap_function(lua, original, path_args)?)?;
        }
    }

    Ok(())
}

fn wrap_function(lua: &Lua, original: Function, path_args: &'static [usize]) -> Result<Function> {
    lua.create_function(move |lua, mut args: MultiValue| {
        let mut working_dir = None;

        for &i in path_args {
            let Some(Value::String(path)) = args.get(i) else {
                continue;
            };

            let path = lua_to_path(&path.as_bytes())?;
            if path.as_os_str().is_empty() || path.is_absolute() {
                continue;
            }

            let dir = working_dir.get_or_insert_with(|| Taskfile::get(lua).working_dir(lua));
            args[i] = Value::String(path_to_lua(lua, &dir.join(path))?);
        }

        original.call::<MultiValue>(args)
    })
}

#[cfg(unix)]
fn lua_to_path(bytes: &[u8]) -> Result<PathBuf> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    Ok(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn lua_to_path(bytes: &[u8]) -> Result<PathBuf> {
    std::str::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|_| mlua::Error::external("path is not valid UTF-8"))
}

#[cfg(unix)]
fn path_to_lua(lua: &Lua, path: &Path) -> Result<LuaString> {
    use std::os::unix::ffi::OsStrExt as _;
    lua.create_string(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_to_lua(lua: &Lua, path: &Path) -> Result<LuaString> {
    lua.create_string(path.to_string_lossy().as_bytes())
}
