use std::{fs, io, path::Path};

use mlua::{Error, Lua, Result, Table};
use serde::Deserialize;
use walkdir::WalkDir;

use super::{LuaPath, at, options};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CopyOptions {
    recursive: bool,
}

pub(super) fn copy(lua: &Lua, (src, dst, opts): (LuaPath, LuaPath, Option<Table>)) -> Result<()> {
    let opts: CopyOptions = options(lua, opts)?;
    let src = src.absolute(lua);
    let dst = dst.absolute(lua);
    let meta = at(&src, fs::symlink_metadata(&src))?;

    if !meta.is_dir() {
        return copy_entry(&src, &dst, meta.file_type());
    }
    if !opts.recursive {
        return Err(Error::runtime(
            "copying a directory requires recursive = true",
        ));
    }

    // Reject a destination inside the source before the walker can see its own output.
    let parent = dst
        .parent()
        .ok_or_else(|| Error::runtime("expected a destination directory"))?;
    let parent = at(parent, parent.canonicalize())?;
    let source = at(&src, src.canonicalize())?;
    if parent.starts_with(source) {
        return Err(Error::runtime("cannot copy a directory into itself"));
    }

    for entry in WalkDir::new(&src).follow_root_links(false) {
        let entry = entry.map_err(Error::external)?;
        let relative = entry.path().strip_prefix(&src).map_err(Error::external)?;
        let target = if relative.as_os_str().is_empty() {
            dst.clone()
        } else {
            dst.join(relative)
        };
        copy_entry(entry.path(), &target, entry.file_type())?;
    }
    Ok(())
}

fn copy_entry(src: &Path, dst: &Path, kind: fs::FileType) -> Result<()> {
    if !kind.is_file() && !kind.is_dir() {
        return Err(Error::external(format!(
            "cannot copy link or special file {}",
            src.display()
        )));
    }

    match fs::symlink_metadata(dst) {
        Ok(meta) => {
            if !(meta.is_dir() && kind.is_dir() || meta.is_file() && kind.is_file()) {
                return Err(Error::external(format!(
                    "incompatible destination {}",
                    dst.display()
                )));
            }

            // std::fs::copy truncates the source when both names refer to the same file.
            if at(dst, same_file::is_same_file(src, dst))? {
                return Err(Error::runtime("source and destination are the same"));
            }
            if kind.is_dir() {
                return Ok(());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return at(dst, Err(e)),
    }

    if kind.is_dir() {
        at(dst, fs::create_dir(dst))
    } else {
        at(dst, fs::copy(src, dst))?;
        Ok(())
    }
}
