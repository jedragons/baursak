use std::{collections::HashMap, env, ffi::OsString, fs, io, path::PathBuf, sync::Arc};

use mlua::{FromLua, Lua, Value};

use crate::taskfile::Taskfile;

#[derive(Clone, Debug, Default)]
pub enum Selection {
    #[default]
    Default,
    File(PathBuf),
    Disabled,
}

impl FromLua for Selection {
    fn from_lua(value: Value, _: &Lua) -> mlua::Result<Self> {
        match value {
            Value::Nil => Ok(Self::Default),
            Value::Boolean(false) => Ok(Self::Disabled),
            Value::String(path) => Ok(Self::File(PathBuf::from(path.to_str()?.as_ref()))),
            _ => Err(mlua::Error::runtime("expected a dotenv file path or false")),
        }
    }
}

// Scope the snapshot to the Lua action's future, including any Lua coroutines.
// Nested run() calls install their own snapshot and restore the caller's on return.
tokio::task_local! {
    pub static CURRENT: Environment;
}

pub fn set_default(lua: &Lua, selection: Selection) -> mlua::Result<()> {
    if CURRENT.try_with(|_| ()).is_ok() {
        return Err(mlua::Error::runtime(
            "dotenv must be called at taskfile scope",
        ));
    }
    let Selection::File(path) = selection else {
        return Err(mlua::Error::runtime("dotenv expects a file path"));
    };
    *Taskfile::get(lua).dotenv.lock().unwrap() = Some(path);
    Ok(())
}

// Store only additions. Child processes inherit the rest directly, including
// empty and non-Unicode process variables.
#[derive(Clone, Default)]
pub struct Environment(Arc<HashMap<String, String>>);

impl Environment {
    pub fn current(lua: &Lua) -> io::Result<Self> {
        match CURRENT.try_with(Clone::clone) {
            Ok(env) => Ok(env),
            Err(_) => Self::load(&Taskfile::get(lua), &Selection::Default),
        }
    }

    pub fn load(file: &Taskfile, selection: &Selection) -> io::Result<Self> {
        let path = match selection {
            Selection::Disabled => return Ok(Self::default()),
            Selection::File(path) => Some(path.clone()),
            Selection::Default => file.dotenv.lock().unwrap().clone(),
        };
        let optional = path.is_none();
        let dir = file.path.parent().expect("taskfile has a parent");
        let path = dir.join(path.unwrap_or_else(|| ".env".into()));
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("could not read dotenv file {path:?}: {e}"),
                ));
            }
        };
        // dotenvy's parse errors contain the original line, which can include secrets.
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid dotenv file {path:?}"),
            )
        };
        let mut values = HashMap::new();
        for entry in dotenvy::from_read_iter(contents.trim_start_matches('\u{feff}').as_bytes()) {
            let (name, value) = entry.map_err(|_| invalid())?;
            if value.contains('\0') {
                return Err(invalid());
            }
            if env::var_os(&name).is_none() {
                values.insert(name, value);
            }
        }
        Ok(Self(Arc::new(values)))
    }

    pub fn variables(&self) -> HashMap<String, String> {
        let mut vars = self.additions().clone();
        vars.extend(
            env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );
        vars
    }

    pub fn additions(&self) -> &HashMap<String, String> {
        &self.0
    }

    pub fn get(&self, name: &str) -> Option<OsString> {
        env::var_os(name).or_else(|| self.0.get(name).map(OsString::from))
    }

    pub fn display<'a>(&self, command: &'a str) -> &'a str {
        if self
            .0
            .values()
            .any(|v| !v.is_empty() && command.contains(v))
        {
            "[redacted]"
        } else {
            command
        }
    }
}
