use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use mlua::{Error, FromLua, Lua, LuaSerdeExt, Result, Table, Value};

use crate::builtins::fs::LuaPath;

#[derive(Default)]
pub(super) enum Stream {
    #[default]
    Inherit,
    Null,
    Pipe,
    Capture,
    Stdout,
    File(Redirect),
}

pub(super) struct Redirect {
    pub file: PathBuf,
    pub append: bool,
}

impl Stream {
    fn parse(lua: &Lua, name: &str, value: Value) -> Result<Self> {
        if let Value::Table(table) = value {
            let file = table.raw_get::<LuaPath>("file")?.0;
            let mut append = false;

            for pair in table.pairs::<String, Value>() {
                let (key, value) = pair?;
                match key.as_str() {
                    "file" => {}
                    "append" if name != "stdin" => append = lua.from_value(value)?,
                    "append" => {
                        return Err(Error::runtime("sh: append only applies to output files"));
                    }
                    _ => return Err(Error::runtime(format!("sh: unknown {name} option '{key}'"))),
                }
            }

            return Ok(Self::File(Redirect { file, append }));
        }

        let mode: String = lua.from_value(value)?;
        match mode.as_str() {
            "inherit" => Ok(Self::Inherit),
            "pipe" if name == "stdin" => Ok(Self::Pipe),
            "null" => Ok(Self::Null),
            "capture" if name != "stdin" => Ok(Self::Capture),
            "stdout" if name == "stderr" => Ok(Self::Stdout),
            _ => Err(Error::runtime(format!("sh: invalid {name} redirection"))),
        }
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub background: bool,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, Option<String>>,
    pub inherit_env: bool,
    pub check: bool,
    pub input: Option<Vec<u8>>,
    pub stdin: Stream,
    pub stdout: Stream,
    pub stderr: Stream,
    pub timeout: Option<Duration>,
}

impl Options {
    pub fn parse(lua: &Lua, table: Option<Table>) -> Result<Self> {
        let mut opts = Self {
            inherit_env: true,
            check: true,
            ..Self::default()
        };
        let Some(table) = table else {
            return Ok(opts);
        };

        // Read input as Lua bytes. It may contain NULs or invalid UTF-8.
        let mut capture = false;
        for pair in table.pairs::<String, Value>() {
            let (name, value) = pair?;
            match name.as_str() {
                "async" => opts.background = lua.from_value(value)?,
                "cwd" => opts.cwd = LuaPath::from_lua(value, lua)?.0,
                "env" => opts.env = environment(value)?,
                "inherit_env" => opts.inherit_env = lua.from_value(value)?,
                "check" => opts.check = lua.from_value(value)?,
                "timeout" => opts.timeout = Some(timeout(lua.from_value(value)?)?),
                "capture" => capture = lua.from_value(value)?,
                "input" => {
                    let Value::String(bytes) = value else {
                        return Err(Error::runtime("sh: input must be a string"));
                    };
                    opts.input = Some(bytes.as_bytes().to_vec());
                }
                "stdin" => opts.stdin = Stream::parse(lua, &name, value)?,
                "stdout" => opts.stdout = Stream::parse(lua, &name, value)?,
                "stderr" => opts.stderr = Stream::parse(lua, &name, value)?,
                _ => return Err(Error::runtime(format!("sh: unknown option '{name}'"))),
            }
        }

        if opts.input.is_some() && table.contains_key("stdin")? {
            return Err(Error::runtime("sh: cannot combine input and stdin"));
        }

        if matches!(opts.stdin, Stream::Pipe) && !opts.background {
            return Err(Error::runtime("sh: stdin='pipe' requires async=true"));
        }

        if capture {
            if table.contains_key("stdout")? || table.contains_key("stderr")? {
                return Err(Error::runtime(
                    "sh: cannot combine capture with stdout or stderr",
                ));
            }
            opts.stdout = Stream::Capture;
            opts.stderr = Stream::Capture;
        }

        Ok(opts)
    }
}

fn timeout(seconds: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| Error::runtime("sh: timeout must be a positive number of seconds"))
}

fn environment(value: Value) -> Result<BTreeMap<String, Option<String>>> {
    let Value::Table(table) = value else {
        return Err(Error::runtime("sh: env must be a table"));
    };

    let mut vars = BTreeMap::new();
    table.for_each(|key: Value, value: Value| {
        let Value::String(key) = key else {
            return Err(Error::runtime("sh: env keys must be strings"));
        };

        let name = key.to_str()?;
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(Error::runtime("sh: invalid environment variable name"));
        }

        let value = match value {
            Value::Boolean(false) => None,
            Value::String(s) if !s.as_bytes().contains(&0) => Some(s.to_str()?.to_owned()),
            _ => {
                return Err(Error::runtime(
                    "sh: env values must be strings without NULs or false",
                ));
            }
        };

        vars.insert(name.to_owned(), value);
        Ok(())
    })?;
    Ok(vars)
}
