use mlua::{Error, FromLua, Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;

use crate::{builtins::fs::LuaPath, cache::files::Patterns};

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

#[derive(Clone, Debug)]
pub struct Config {
    pub patterns: Vec<String>,
    pub force_restart: bool,
    pub on_reload: Option<mlua::Function>,
    pub restart_on_exit: Restart,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            patterns: Vec::new(),
            force_restart: true,
            on_reload: None,
            restart_on_exit: Restart::Any(false),
        }
    }
}

impl FromLua for Config {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let table = Table::from_lua(value, lua)?;
        let mut config = Self::default();

        if table.contains_key("on_reload")? && table.contains_key("force_restart")? {
            return Err(Error::runtime(
                "on_reload and force_restart cannot be combined",
            ));
        }

        if table.raw_len() > 0 {
            config.patterns = LuaPath::glob_list(table)?;
        } else {
            for pair in table.pairs::<String, Value>() {
                let (key, value) = pair?;
                match key.as_str() {
                    "patterns" => {
                        config.patterns = LuaPath::glob_list(Table::from_lua(value, lua)?)?
                    }
                    "on_reload" => config.on_reload = Some(mlua::Function::from_lua(value, lua)?),
                    "force_restart" => config.force_restart = lua.from_value(value)?,
                    "restart_on_exit" => config.restart_on_exit = lua.from_value(value)?,
                    _ => return Err(Error::runtime(format!("unknown watch field `{key}`"))),
                }
            }
        }

        Patterns::new(&config.patterns).map_err(Error::external)?;
        Ok(config)
    }
}
