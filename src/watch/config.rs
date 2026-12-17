use mlua::{FromLua, Lua, Value};
use serde::Deserialize;

use crate::cache::files::Patterns;

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Restart {
    Any(bool),
    Code(i32),
}

impl Restart {
    pub fn matches(&self, code: i32) -> bool {
        match self {
            Self::Any(enabled) => *enabled,
            Self::Code(expected) => *expected == code,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub patterns: Vec<String>,
    pub force_restart: bool,
    pub restart_on_exit: Restart,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            patterns: Vec::new(),
            force_restart: true,
            restart_on_exit: Restart::Any(false),
        }
    }
}

impl FromLua for Config {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        use mlua::LuaSerdeExt;

        let table = match value {
            Value::Nil => return Ok(Self::default()),
            Value::Table(table) => table,
            _ => return Err(mlua::Error::runtime("expected glob list or options table")),
        };
        let patterns = if table.raw_len() == 0 {
            table.raw_get::<Option<mlua::Table>>("patterns")?
        } else {
            Some(table.clone())
        };
        if let Some(list) = patterns {
            let len = list.raw_len();
            list.for_each(|key: Value, value: Value| {
                if !matches!(key, Value::Integer(i) if i > 0 && i <= len as i64)
                    || !matches!(value, Value::String(_))
                {
                    return Err(mlua::Error::runtime("expected a list of glob strings"));
                }
                Ok(())
            })?;
        }
        let config = if table.raw_len() == 0 {
            lua.from_value(Value::Table(table))?
        } else {
            Self {
                patterns: lua.from_value(Value::Table(table))?,
                ..Self::default()
            }
        };
        Patterns::new(&config.patterns).map_err(mlua::Error::external)?;
        Ok(config)
    }
}
