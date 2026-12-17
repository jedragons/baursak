mod copy;
mod path;
mod walk;

use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::SystemTime,
};

use mlua::{Error, Lua, LuaSerdeExt, LuaString, Result, Table, Value};
use serde::{Deserialize, de::DeserializeOwned};

use crate::taskfile::Taskfile;
pub(crate) use path::LuaPath;

pub(super) fn library(lua: &Lua) -> Result<Table> {
    let fs = operations(lua)?;
    fs.set("path", lua.create_function(|_, path: LuaPath| Ok(path))?)?;
    fs.set(
        "cwd",
        lua.create_function(|lua, ()| Ok(LuaPath(Taskfile::get(lua).working_dir())))?,
    )?;
    fs.set(
        "glob",
        lua.create_function(|lua, patterns| walk::glob(lua, (LuaPath(".".into()), patterns)))?,
    )?;
    Ok(fs)
}

fn operations(lua: &Lua) -> Result<Table> {
    let ops = lua.create_table()?;
    ops.set(
        "exists",
        lua.create_function(|lua, p: LuaPath| {
            let path = p.absolute(lua);
            at(&path, path.try_exists())
        })?,
    )?;
    ops.set(
        "is_file",
        lua.create_function(|lua, p: LuaPath| Ok(p.absolute(lua).is_file()))?,
    )?;
    ops.set(
        "is_dir",
        lua.create_function(|lua, p: LuaPath| Ok(p.absolute(lua).is_dir()))?,
    )?;
    ops.set(
        "is_symlink",
        lua.create_function(|lua, p: LuaPath| Ok(p.absolute(lua).is_symlink()))?,
    )?;
    ops.set("stat", lua.create_function(stat)?)?;
    ops.set("read", lua.create_function(read)?)?;
    ops.set(
        "write",
        lua.create_function(|lua, (p, data): (LuaPath, LuaString)| {
            let path = p.absolute(lua);
            at(&path, fs::write(&path, data.as_bytes()))
        })?,
    )?;
    ops.set("append", lua.create_function(append)?)?;
    ops.set("touch", lua.create_function(touch)?)?;
    ops.set("mkdir", lua.create_function(mkdir)?)?;
    ops.set("copy", lua.create_function(copy::copy)?)?;
    ops.set(
        "rename",
        lua.create_function(|lua, (src, dst): (LuaPath, LuaPath)| {
            let src = src.absolute(lua);
            let dst = dst.absolute(lua);
            fs::rename(&src, &dst).map_err(|e| {
                Error::external(format!(
                    "rename {} to {}: {e}",
                    src.display(),
                    dst.display()
                ))
            })
        })?,
    )?;
    ops.set("remove", lua.create_function(remove)?)?;
    ops.set(
        "list",
        lua.create_function(|lua, p| walk::entries(lua, p, false, None))?,
    )?;
    ops.set(
        "walk",
        lua.create_function(|lua, p| walk::entries(lua, p, true, None))?,
    )?;
    Ok(ops)
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T> {
    result.map_err(|e| Error::external(format!("{}: {e}", path.display())))
}

fn stat(lua: &Lua, p: LuaPath) -> Result<Table> {
    let path = p.absolute(lua);
    let meta = at(&path, fs::symlink_metadata(&path))?;
    let result = lua.create_table()?;
    result.set("size", meta.len())?;
    result.set("is_file", meta.is_file())?;
    result.set("is_dir", meta.is_dir())?;
    result.set("is_symlink", meta.is_symlink())?;
    let modified = at(&path, meta.modified())?;
    let seconds = match modified.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    };
    result.set("modified", seconds)?;
    Ok(result)
}

fn read(lua: &Lua, p: LuaPath) -> Result<LuaString> {
    let path = p.absolute(lua);
    lua.create_string(at(&path, fs::read(&path))?)
}

fn append(lua: &Lua, (p, data): (LuaPath, LuaString)) -> Result<()> {
    let path = p.absolute(lua);
    let mut file = at(&path, File::options().create(true).append(true).open(&path))?;
    at(&path, file.write_all(&data.as_bytes()))
}

fn touch(lua: &Lua, p: LuaPath) -> Result<()> {
    let path = p.absolute(lua);
    let file = at(
        &path,
        File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path),
    )?;
    at(&path, file.set_modified(SystemTime::now()))
}

fn options<T: DeserializeOwned + Default>(lua: &Lua, opts: Option<Table>) -> Result<T> {
    match opts {
        Some(table) => lua.from_value(Value::Table(table)),
        None => Ok(T::default()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Mkdir {
    parents: bool,
    exist_ok: bool,
}

fn mkdir(lua: &Lua, (p, opts): (LuaPath, Option<Table>)) -> Result<()> {
    let opts: Mkdir = options(lua, opts)?;
    let path = p.absolute(lua);
    if opts.parents
        && let Some(parent) = path.parent()
    {
        at(parent, fs::create_dir_all(parent))?;
    }
    match fs::create_dir(&path) {
        Err(e) if opts.exist_ok && e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {
            Ok(())
        }
        result => at(&path, result),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Remove {
    recursive: bool,
    missing_ok: bool,
}

fn remove(lua: &Lua, (p, opts): (LuaPath, Option<Table>)) -> Result<()> {
    let opts: Remove = options(lua, opts)?;
    let path = p.absolute(lua);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if opts.missing_ok && e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => at(&path, result)?,
    };
    if meta.is_dir() {
        if opts.recursive {
            let cwd = Taskfile::get(lua).working_dir();
            let target = at(&path, path.canonicalize())?;
            if p.0.file_name().is_none() || at(&cwd, cwd.canonicalize())?.starts_with(target) {
                return Err(Error::runtime(
                    "refusing to recursively remove a root, working directory or ancestor",
                ));
            }
            return at(&path, fs::remove_dir_all(&path));
        }
        return at(&path, fs::remove_dir(&path));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if meta.file_type().is_symlink_dir() {
            return at(&path, fs::remove_dir(&path));
        }
    }
    at(&path, fs::remove_file(&path))
}
