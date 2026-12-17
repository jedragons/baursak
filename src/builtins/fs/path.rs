use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
};

use mlua::{
    Error, FromLua, Lua, MetaMethod, Result, Table, UserData, UserDataFields, UserDataMethods,
    Value,
};

use crate::taskfile::Taskfile;

// Keep relative paths relative until an operation needs the task's working directory.
#[derive(Clone)]
pub(crate) struct LuaPath(pub PathBuf);

impl FromLua for LuaPath {
    fn from_lua(value: Value, lua: &Lua) -> Result<Self> {
        match value {
            Value::UserData(data) => Ok(data.borrow::<Self>()?.clone()),
            Value::String(s) if !s.as_bytes().is_empty() && !s.as_bytes().contains(&0) => {
                Ok(Self(PathBuf::from_lua(Value::String(s), lua)?))
            }
            _ => Err(Error::runtime(
                "expected a Path or non-empty path string without NULs",
            )),
        }
    }
}

impl LuaPath {
    pub(super) fn into_glob(self) -> Result<String> {
        self.0
            .into_os_string()
            .into_string()
            .map_err(|_| Error::runtime("expected a UTF-8 glob pattern"))
    }

    pub(crate) fn glob_list(table: Table) -> Result<Vec<String>> {
        let mut globs = Vec::new();

        for path in table.sequence_values::<Self>() {
            globs.push(path?.into_glob()?);
        }

        if globs.len() != table.pairs::<Value, Value>().count() {
            return Err(Error::runtime(
                "expected a list of glob patterns without gaps or named fields",
            ));
        }

        Ok(globs)
    }

    pub(super) fn absolute(&self, lua: &Lua) -> PathBuf {
        Taskfile::get(lua).working_dir().join(&self.0)
    }

    fn from_part(part: &Path) -> Self {
        if part.as_os_str().is_empty() {
            Self(".".into())
        } else {
            Self(part.to_owned())
        }
    }

    fn relative_to(&self, base: &Self) -> Result<Self> {
        // Ignore an explicit current directory while preserving ./program in sh arguments.
        let path = self.0.strip_prefix(".").unwrap_or(&self.0);
        let base = base.0.strip_prefix(".").unwrap_or(&base.0);
        if path.is_absolute() == base.is_absolute()
            && let Ok(part) = path.strip_prefix(base)
        {
            return Ok(Self::from_part(part));
        }
        Err(Error::runtime(format!(
            "{} is outside {}",
            self.0.display(),
            base.display()
        )))
    }

    fn with_name(&self, name: String) -> Result<Self> {
        if self.0.file_name().is_none()
            || name.contains('\0')
            || Path::new(&name).file_name() != Some(name.as_ref())
        {
            return Err(Error::runtime("expected a single file name"));
        }
        Ok(Self(self.0.with_file_name(name)))
    }

    fn with_extension(&self, extension: String) -> Result<Self> {
        let extension = extension.strip_prefix('.').unwrap_or(&extension);
        if self.0.file_name().is_none()
            || extension.contains(std::path::is_separator)
            || extension.contains('\0')
        {
            return Err(Error::runtime("invalid extension or missing file name"));
        }
        Ok(Self(self.0.with_extension(extension)))
    }
}

impl UserData for LuaPath {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        // Lua passes the receiver as argument one, so fs.copy(p, dst)
        // and p:copy(dst) can use exactly the same callback.
        fields.add_meta_field_with(MetaMethod::Index, super::operations);
        fields.add_field_method_get("name", |_, p| {
            Ok(p.0.file_name().unwrap_or_default().to_owned())
        });
        fields.add_field_method_get("stem", |_, p| {
            Ok(p.0.file_stem().unwrap_or_default().to_owned())
        });
        fields.add_field_method_get("extension", |_, p| {
            let mut extension = OsString::new();
            if let Some(ext) = p.0.extension() {
                extension.push(".");
                extension.push(ext);
            }
            Ok(extension)
        });
        fields.add_field_method_get("parent", |_, p| {
            Ok(Self::from_part(p.0.parent().unwrap_or(&p.0)))
        });
        fields.add_field_method_get("parts", |lua, p| {
            lua.create_sequence_from(
                p.0.components()
                    .filter(|c| *c != Component::CurDir)
                    .map(|c| c.as_os_str()),
            )
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, p, ()| Ok(p.0.clone()));
        methods.add_meta_method(MetaMethod::Eq, |_, p, other: Self| Ok(p.0 == other.0));
        methods.add_meta_function(MetaMethod::Div, |_, (left, right): (Self, Self)| {
            Ok(Self(left.0.join(right.0)))
        });
        methods.add_method("is_absolute", |_, p, ()| Ok(p.0.is_absolute()));
        methods.add_method("absolute", |lua, p, ()| Ok(Self(p.absolute(lua))));
        methods.add_method("resolve", |lua, p, ()| {
            let path = p.absolute(lua);
            Ok(Self(super::at(&path, path.canonicalize())?))
        });
        methods.add_method("with_name", |_, p, name| p.with_name(name));
        methods.add_method("with_extension", |_, p, ext| p.with_extension(ext));
        methods.add_method("relative_to", |_, p, base: Self| p.relative_to(&base));
        methods.add_function("glob", super::walk::glob);
    }
}
