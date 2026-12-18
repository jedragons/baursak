use mlua::{Error, Lua, MultiValue, Result, Value};
use semver::VersionReq;

use super::Tool;
use crate::taskfile::Taskfile;

fn text(value: Value, field: &str) -> Result<String> {
    if let Value::String(s) = value {
        let s = s.to_str()?;
        if !s.trim().is_empty() && !s.contains('\0') {
            return Ok(s.to_owned());
        }
    }

    Err(Error::runtime(format!(
        "tool {field} must be a non-empty string"
    )))
}

fn install(value: Value) -> Result<Option<String>> {
    let Value::Table(table) = value else {
        return text(value, "install").map(Some);
    };

    let mut hint = None;

    for pair in table.pairs::<String, Value>() {
        let (os, value) = pair?;
        if !matches!(os.as_str(), "linux" | "macos" | "windows") {
            return Err(Error::runtime(format!(
                "tool install: unknown platform '{os}'"
            )));
        }
        let message = text(value, "install hint")?;
        if os == std::env::consts::OS {
            hint = Some(message);
        }
    }

    if table.is_empty() {
        return Err(Error::runtime("tool install needs at least one hint"));
    }
    Ok(hint)
}

pub fn declare(lua: &Lua, mut args: MultiValue) -> Result<()> {
    let name = text(args.pop_front().unwrap_or_default(), "name")?;
    let mut tool = Tool {
        name,
        ..Tool::default()
    };

    if let Some(options) = args.pop_front() {
        let Value::Table(options) = options else {
            return Err(Error::runtime("tool options must be a table"));
        };
        if !args.is_empty() {
            return Err(Error::runtime("tool expects a name and optional table"));
        }

        for pair in options.pairs::<String, Value>() {
            let (key, value) = pair?;
            match key.as_str() {
                "install" => tool.hint = install(value)?,
                "version" => {
                    let version = text(value, "version")?;
                    tool.version = Some(VersionReq::parse(&version).map_err(|e| {
                        Error::runtime(format!(
                            "tool '{}': invalid version '{version}': {e}",
                            tool.name
                        ))
                    })?);
                }
                "check" => {
                    let Value::Function(check) = value else {
                        return Err(Error::runtime("tool check must be a function"));
                    };
                    tool.check = Some(check);
                }
                _ => return Err(Error::runtime(format!("unknown tool option '{key}'"))),
            }
        }
    }

    if tool.check.is_some() && tool.version.is_some() {
        return Err(Error::runtime("tool check and version cannot be combined"));
    }

    let file = Taskfile::get(lua);
    let mut tools = file.tools.lock().unwrap();
    if tools.iter().any(|other| other.name == tool.name) {
        return Err(Error::runtime(format!("duplicate tool '{}'", tool.name)));
    }
    tools.push(tool);
    Ok(())
}
