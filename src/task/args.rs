use std::collections::{BTreeMap, HashMap, HashSet};

use mlua::{Error, Lua, LuaSerdeExt, Value};
use serde::{Deserialize, Serialize};

use super::Task;
use crate::errors::RunError;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Argument {
    pub name: String,
    #[serde(default)]
    pub optional: bool,
    pub default: Option<String>,
}

impl Argument {
    fn is_required(&self) -> bool {
        !self.optional && self.default.is_none()
    }

    pub fn parse_list(lua: &Lua, value: Value) -> mlua::Result<Vec<Self>> {
        let Value::Table(table) = value else {
            return Err(Error::external("expected an ordered list"));
        };

        let mut args = Vec::new();
        let mut names = HashSet::new();
        let mut seen_optional = false;

        for entry in table.sequence_values::<Value>() {
            let arg: Self = match entry? {
                Value::String(name) => Self {
                    name: name.to_str()?.to_owned(),
                    optional: false,
                    default: None,
                },
                record @ Value::Table(_) => lua.from_value(record)?,
                _ => return Err(Error::external("expected a string or argument record")),
            };

            if !names.insert(arg.name.clone()) {
                return Err(Error::external(format!(
                    "duplicate argument `{}`",
                    arg.name
                )));
            }
            if arg.optional && arg.default.is_some() {
                return Err(Error::external(format!(
                    "argument `{}` cannot have both optional=true and a default",
                    arg.name
                )));
            }
            if seen_optional && arg.is_required() {
                return Err(Error::external(format!(
                    "required argument `{}` must come before optional arguments and arguments with defaults",
                    arg.name
                )));
            }

            seen_optional |= !arg.is_required();
            args.push(arg);
        }

        if table.pairs::<Value, Value>().count() != args.len() {
            return Err(Error::external("expected an ordered list without gaps"));
        }
        Ok(args)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct TaskArgs {
    // Lua indices start at one. Keep holes so later values stay in position.
    positional: BTreeMap<usize, String>,
    named: BTreeMap<String, String>,
}

impl TaskArgs {
    pub fn from_cli(values: &[String]) -> Self {
        Self {
            positional: (1..).zip(values.iter().cloned()).collect(),
            ..Self::default()
        }
    }

    pub fn from_lua(value: Value) -> mlua::Result<Self> {
        let table = match value {
            Value::Nil => return Ok(Self::default()),
            Value::Table(table) => table,
            _ => return Err(Error::external("expected a table of task arguments")),
        };

        let mut args = Self::default();
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let Value::String(value) = value else {
                return Err(Error::external("task argument values must be strings"));
            };
            let value = value.to_str()?.to_owned();

            match key {
                Value::String(name) => {
                    args.named.insert(name.to_str()?.to_owned(), value);
                }
                Value::Integer(i) if i > 0 => {
                    args.positional
                        .insert(usize::try_from(i).map_err(Error::external)?, value);
                }
                _ => {
                    return Err(Error::external(
                        "expected an argument name or positive index",
                    ));
                }
            }
        }
        Ok(args)
    }

    pub fn resolve(self, task: &Task) -> Result<ResolvedArgs, RunError> {
        let invalid = |message| RunError::Arguments {
            task: task.name.clone(),
            message,
        };

        let mut values: BTreeMap<_, _> = self
            .named
            .into_iter()
            .map(|(name, value)| (name, Some(value)))
            .collect();

        let Some(schema) = &task.args else {
            return Ok(ResolvedArgs {
                values,
                extra: self.positional,
            });
        };

        for name in values.keys() {
            if !schema.iter().any(|arg| arg.name == *name) {
                return Err(invalid(format!("unknown argument `{name}`")));
            }
        }

        for (index, value) in self.positional {
            let Some(arg) = schema.get(index - 1) else {
                return Err(invalid(format!(
                    "too many positional arguments: expected at most {}, got argument at position {index}",
                    schema.len()
                )));
            };
            if values.insert(arg.name.clone(), Some(value)).is_some() {
                return Err(invalid(format!("duplicate argument `{}`", arg.name)));
            }
        }

        for arg in schema {
            if values.contains_key(&arg.name) {
                continue;
            }
            if arg.is_required() {
                return Err(invalid(format!("missing required argument `{}`", arg.name)));
            }

            values.insert(arg.name.clone(), arg.default.clone());
        }

        Ok(ResolvedArgs {
            values,
            extra: BTreeMap::new(),
        })
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub struct ResolvedArgs {
    // None masks an environment variable for an omitted optional argument.
    values: BTreeMap<String, Option<String>>,
    // Unbound positions still affect cache identity.
    extra: BTreeMap<usize, String>,
}

impl ResolvedArgs {
    // A workspace reference has no local schema. The defining project
    // validates named arguments and positions against its own task.
    pub(crate) fn unbound(self) -> TaskArgs {
        TaskArgs {
            positional: self.extra,
            named: self
                .values
                .into_iter()
                .filter_map(|(name, value)| value.map(|v| (name, v)))
                .collect(),
        }
    }

    pub fn merge(self, mut env: HashMap<String, String>) -> HashMap<String, String> {
        for (name, value) in self.values {
            if let Some(value) = value {
                env.insert(name, value);
            } else {
                env.remove(&name);
            }
        }
        env
    }

    pub(super) fn get(&self, name: &str) -> Option<&Option<String>> {
        self.values.get(name)
    }
}
