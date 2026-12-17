use std::path::Path;

use mlua::{Error, FromLua, Function, Lua, Result, Value};
use walkdir::WalkDir;

use super::LuaPath;
use crate::cache::files::Patterns;

pub(super) fn glob(lua: &Lua, (base, value): (LuaPath, Value)) -> Result<Function> {
    let globs = match value {
        Value::Table(table) => LuaPath::glob_list(table)?,
        value => vec![LuaPath::from_lua(value, lua)?.into_glob()?],
    };
    if globs.is_empty() {
        return Err(Error::runtime("expected at least one glob pattern"));
    }

    let patterns = Patterns::new(&globs).map_err(Error::external)?;
    let recursive = globs
        .iter()
        .any(|g| g.contains("**") || g.contains(std::path::is_separator));
    entries(lua, base, recursive, Some(patterns))
}

pub(super) fn entries(
    lua: &Lua,
    base: LuaPath,
    recursive: bool,
    patterns: Option<Patterns>,
) -> Result<Function> {
    let root = base.absolute(lua);
    let mut walk = WalkDir::new(&root)
        .min_depth(1)
        .follow_root_links(false)
        .sort_by_file_name();
    if !recursive {
        walk = walk.max_depth(1);
    }
    let mut iter = walk.into_iter();
    lua.create_function_mut(move |_, ()| {
        while let Some(entry) = iter.next() {
            let entry = entry.map_err(Error::external)?;
            let relative = entry.path().strip_prefix(&root).map_err(Error::external)?;
            if let Some(patterns) = &patterns {
                if entry.file_type().is_dir() {
                    // Prune unrelated trees without following symlinks in a glob's literal prefix.
                    if !patterns
                        .roots()
                        .any(|prefix| prefix.starts_with(relative) || relative.starts_with(prefix))
                    {
                        iter.skip_current_dir();
                    }
                    continue;
                }
                if !entry.file_type().is_file() || !patterns.matches_path(relative) {
                    continue;
                }
            }
            let path = if base.0 == Path::new(".") {
                relative.to_owned()
            } else {
                base.0.join(relative)
            };
            return Ok(Some(LuaPath(path)));
        }
        Ok(None)
    })
}
