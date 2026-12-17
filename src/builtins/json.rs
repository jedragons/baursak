use mlua::{Error, Lua, LuaSerdeExt, Result, Table, Value};
use serde::Deserialize;
use serde_json::Value as Json;

pub(super) fn library(lua: &Lua) -> Result<Table> {
    let json = lua.create_table()?;
    json.set("null", Value::NULL)?;
    json.set("array", lua.create_function(array)?)?;
    json.set("decode", lua.create_function(decode)?)?;
    json.set("encode", lua.create_function(encode)?)?;
    Ok(json)
}

fn array(lua: &Lua, args: mlua::MultiValue) -> Result<Table> {
    if !args.is_empty() {
        return Err(Error::runtime("json.array takes no arguments"));
    }

    let table = lua.create_table()?;
    table.set_metatable(Some(lua.array_metatable()))?;
    Ok(table)
}

fn decode(lua: &Lua, text: Value) -> Result<Value> {
    let Value::String(text) = text else {
        return Err(Error::runtime("json.decode expects a string"));
    };

    let value: Json = serde_json::from_slice(&text.as_bytes())
        .map_err(|error| Error::runtime(format!("json.decode: {error}")))?;

    // mlua silently converts unsigned integers above i64::MAX to floats.
    if has_oversized_integer(&value) {
        return Err(Error::runtime("json.decode: integer exceeds Lua's range"));
    }

    lua.to_value(&value)
}

fn has_oversized_integer(value: &Json) -> bool {
    match value {
        Json::Number(n) => n.is_u64() && !n.is_i64(),
        Json::Array(items) => items.iter().any(has_oversized_integer),
        Json::Object(fields) => fields.values().any(has_oversized_integer),
        _ => false,
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    pretty: bool,
}

fn encode(lua: &Lua, (value, options): (Value, Option<Table>)) -> Result<String> {
    let options = match options {
        Some(table) => lua.from_value::<Options>(Value::Table(table))?,
        None => Options::default(),
    };

    let value = to_json(lua, value, &mut Vec::new())?;
    if options.pretty {
        serde_json::to_string_pretty(&value)
    } else {
        serde_json::to_string(&value)
    }
    .map_err(Error::external)
}

fn to_json(lua: &Lua, value: Value, parents: &mut Vec<Table>) -> Result<Json> {
    let Value::Table(table) = value else {
        return scalar(value);
    };

    // Match serde_json's default decoding limit for nested containers.
    if parents.len() >= 127 {
        return Err(Error::runtime("json.encode: nesting limit exceeded"));
    }
    if parents.contains(&table) {
        return Err(Error::runtime("json.encode: cyclic table"));
    }

    parents.push(table.clone());
    let len = table.raw_len();
    let result = if len > 0 || table.metatable() == Some(lua.array_metatable()) {
        encode_array(lua, table, len, parents)
    } else {
        encode_object(lua, table, parents)
    };
    parents.pop();
    result
}

fn scalar(value: Value) -> Result<Json> {
    match value {
        Value::Nil => Ok(Json::Null),
        value if value.is_null() => Ok(Json::Null),
        Value::Boolean(b) => Ok(Json::Bool(b)),
        Value::Integer(i) => Ok(Json::from(i)),
        Value::Number(n) if n.is_finite() => Ok(Json::from(n)),
        Value::Number(_) => Err(Error::runtime("json.encode: expected a finite number")),
        Value::String(s) => Ok(Json::String(s.to_str()?.to_owned())),
        other => Err(Error::runtime(format!(
            "json.encode: cannot encode {}",
            other.type_name()
        ))),
    }
}

// Lua's length operator alone can hide holes and extra fields. Check every
// raw key, including on arrays returned by json.decode.
fn encode_array(lua: &Lua, table: Table, len: usize, parents: &mut Vec<Table>) -> Result<Json> {
    let mut count = 0;
    table.for_each(|key: Value, _: Value| {
        if !matches!(key, Value::Integer(i) if i > 0 && i <= len as i64) {
            return Err(Error::runtime("json.encode: expected a dense array"));
        }
        count += 1;
        Ok(())
    })?;

    if count != len {
        return Err(Error::runtime("json.encode: sparse array"));
    }

    let mut items = Vec::with_capacity(len);
    for i in 1..=len {
        items.push(to_json(lua, table.raw_get(i)?, parents)?);
    }
    Ok(Json::Array(items))
}

fn encode_object(lua: &Lua, table: Table, parents: &mut Vec<Table>) -> Result<Json> {
    let mut fields = serde_json::Map::new();
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair?;
        let Value::String(key) = key else {
            return Err(Error::runtime("json.encode: expected string object keys"));
        };
        fields.insert(key.to_str()?.to_owned(), to_json(lua, value, parents)?);
    }
    Ok(Json::Object(fields))
}
