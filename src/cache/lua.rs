//! Hash Lua values without invoking user code. Visiting the whole _ENV costs
//! some extra misses, but also covers computed global names and rawget.

use std::{collections::HashMap, fs, path::PathBuf};

use mlua::{Function, Lua, LuaSerdeExt, Table, Value, ffi};
use serde::{Deserialize, Serialize};

use super::digest;

#[derive(Default)]
pub(crate) struct Builtins {
    // Keep references alive so Lua cannot recycle an identity after reassignment.
    known: HashMap<usize, (Vec<u8>, Value)>,
    searchers: Vec<Function>,
}

impl Builtins {
    pub fn capture(lua: &Lua) -> mlua::Result<Self> {
        let mut builtins = Self::default();
        builtins.visit(Value::Table(lua.globals()), b"", &mut 0)?;

        let package: Table = lua.globals().raw_get("package")?;
        builtins.searchers = package.raw_get("searchers")?;
        Ok(builtins)
    }

    fn known_table(&self, table: &Table) -> bool {
        self.known.contains_key(&(table.to_pointer() as usize))
    }

    fn visit(&mut self, value: Value, origin: &[u8], index: &mut usize) -> mlua::Result<()> {
        if !matches!(
            value,
            Value::Table(_) | Value::Function(_) | Value::UserData(_)
        ) {
            return Ok(());
        }

        let id = value.to_pointer() as usize;
        if self.known.contains_key(&id) {
            return Ok(());
        }

        // Native functions have no Lua bytecode. Identify exports by their
        // library digest and position in a deterministic walk of the module.
        let mut key = origin.to_vec();
        key.extend(index.to_le_bytes());
        *index += 1;
        self.known.insert(id, (key, value.clone()));

        if let Value::Table(table) = value {
            if !origin.is_empty()
                && let Some(mt) = table.metatable()
            {
                self.visit(Value::Table(mt), origin, index)?;
            }
            for (_, child) in entries(&table)? {
                self.visit(child, origin, index)?;
            }
        }
        Ok(())
    }
}

fn scalar(value: &Value) -> Option<Vec<u8>> {
    let (tag, bytes) = match value {
        Value::Nil => (0, vec![]),
        Value::Boolean(v) => (1, vec![*v as u8]),
        Value::Integer(v) => (2, v.to_le_bytes().to_vec()),
        Value::Number(v) => (3, v.to_bits().to_le_bytes().to_vec()),
        Value::String(v) => (4, v.as_bytes().to_vec()),
        v if v.is_null() => (5, vec![]),
        _ => return None,
    };

    let mut encoded = vec![tag];
    encoded.extend(bytes);
    Some(encoded)
}

fn entries(table: &Table) -> mlua::Result<Vec<(Vec<u8>, Value)>> {
    let mut entries = Vec::new();
    table.for_each(|key: Value, value: Value| {
        let key = scalar(&key).ok_or_else(|| mlua::Error::external("opaque table key"))?;
        entries.push((key, value));
        Ok(())
    })?;

    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

pub(crate) fn signature(lua: &Lua, value: Value) -> Option<String> {
    let builtins = lua.app_data_ref::<Builtins>()?;
    let mut graph = Graph {
        lua,
        builtins: &builtins,
        seen: HashMap::new(),
        cells: HashMap::new(),
        hash: blake3::Hasher::new(),
    };

    graph.visit(value, 0)?;
    Some(graph.hash.finalize().to_string())
}

struct Graph<'a> {
    lua: &'a Lua,
    builtins: &'a Builtins,
    seen: HashMap<usize, usize>,
    cells: HashMap<usize, usize>,
    hash: blake3::Hasher,
}

impl Graph<'_> {
    fn field(&mut self, tag: u8, data: &[u8]) {
        self.hash.update(&[tag]);
        self.hash.update(&(data.len() as u64).to_le_bytes());
        self.hash.update(data);
    }

    fn visit(&mut self, value: Value, depth: usize) -> Option<()> {
        if depth > 64 {
            return None;
        }

        if let Some(bytes) = scalar(&value) {
            self.field(b's', &bytes);
            return Some(());
        }

        let id = value.to_pointer() as usize;
        if !matches!(value, Value::Table(_))
            && let Some((index, _)) = self.builtins.known.get(&id)
        {
            self.field(b'b', index);
            return Some(());
        }

        if let Some(index) = self.seen.get(&id) {
            self.field(b'r', &index.to_le_bytes());
            return Some(());
        }
        self.seen.insert(id, self.seen.len());

        match value {
            Value::UserData(data) => {
                let path = data.borrow::<crate::builtins::fs::LuaPath>().ok()?;
                self.field(b'p', path.0.as_os_str().as_encoded_bytes());
            }
            Value::Table(table) => {
                // A captured JSON array remains distinct from an empty object.
                let tag = match table.metatable() {
                    None => b't',
                    Some(mt) if mt == self.lua.array_metatable() => b'a',
                    Some(mt)
                        if self.builtins.known_table(&table) && self.builtins.known_table(&mt) =>
                    {
                        self.visit(Value::Table(mt), depth + 1)?;
                        b'm'
                    }
                    _ => return None,
                };
                let entries = entries(&table).ok()?;
                self.field(tag, &entries.len().to_le_bytes());
                for (key, child) in entries {
                    self.field(b'k', &key);
                    self.visit(child, depth + 1)?;
                }
            }
            Value::Function(function) => self.visit_function(function, depth)?,
            _ => return None,
        }
        Some(())
    }

    fn visit_function(&mut self, function: Function, depth: usize) -> Option<()> {
        let info = function.info();
        if info.what == "C" {
            return None;
        }

        self.field(b'f', &function.dump(true));
        self.field(b'n', &[info.num_upvalues]);

        for i in 1..=info.num_upvalues {
            // SAFETY: exec_raw puts the function at -1 and reserves
            // space. The index comes from this Lua closure's nups.
            // Neither operation calls Lua or exposes the debug library.
            let mut cell = 0;
            let upvalue = unsafe {
                self.lua
                    .exec_raw::<Value>(&function, |state| {
                        cell = ffi::lua_upvalueid(state, -1, i.into()) as usize;
                        if !ffi::lua_getupvalue(state, -1, i.into()).is_null() {
                            ffi::lua_remove(state, -2);
                        } else {
                            cell = 0;
                        }
                    })
                    .ok()?
            };
            if cell == 0 {
                return None;
            }

            // Distinguish shared upvalues from equal independent values.
            let next = self.cells.len();
            let index = *self.cells.entry(cell).or_insert(next);
            self.field(b'u', &index.to_le_bytes());
            self.visit(upvalue, depth + 1)?;
        }

        Some(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Module {
    name: String,
    signature: String,
    #[serde(default)]
    native: bool,
}

impl Module {
    fn resolve(lua: &Lua, name: &str) -> Option<(PathBuf, bool)> {
        let package: Table = lua.globals().raw_get("package").ok()?;

        // Reproduce only standard Lua and C file search. Custom loaders, preloads,
        // and metatables may resolve names using arbitrary code.
        let builtins = lua.app_data_ref::<Builtins>()?;
        let searchers: Table = package.raw_get("searchers").ok()?;
        let preload: Table = package.raw_get("preload").ok()?;

        if package.metatable().is_some()
            || searchers.metatable().is_some()
            || preload.metatable().is_some()
            || !preload.raw_get::<Value>(name).ok()?.is_nil()
            || searchers.raw_len() != builtins.searchers.len()
        {
            return None;
        }

        for (i, standard) in builtins.searchers.iter().enumerate() {
            if searchers.raw_get::<Function>(i + 1).ok()? != *standard {
                return None;
            }
        }

        let search = |field: &str, name: &str| {
            let path: String = package.raw_get(field).ok()?;
            let stem = name.replace('.', std::path::MAIN_SEPARATOR_STR);
            path.split(';')
                .map(|p| PathBuf::from(p.replace('?', &stem)))
                .find(|p| p.is_file())
        };

        if let Some(path) = search("path", name) {
            return Some((path, false));
        }

        // Lua's final searcher also tries the root library of a dotted name.
        let path = search("cpath", name).or_else(|| search("cpath", name.split_once('.')?.0))?;
        Some((path, true))
    }

    pub fn watch(&self, lua: &Lua) {
        if let Some((path, _)) = Self::resolve(lua, &self.name) {
            crate::watch::file(&path);
        }
    }

    fn read(lua: &Lua, name: String) -> Option<Self> {
        let (file, native) = Self::resolve(lua, &name)?;
        crate::watch::file(&file);

        let contents = fs::read(&file).ok()?;
        let signature = digest((file, blake3::hash(&contents).as_bytes())).ok()?;
        Some(Self {
            name,
            signature,
            native,
        })
    }

    pub fn unchanged(&self, lua: &Lua) -> bool {
        Self::read(lua, self.name.clone()).as_ref() == Some(self)
    }
}

pub(crate) fn install(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    let require: Function = globals.raw_get("require")?;

    globals.raw_set(
        "require",
        lua.create_function(move |lua, args: mlua::MultiValue| {
            let untracked = !crate::watch::active()
                && super::ACTIVE
                    .try_with(|s| s.trace.borrow().is_none())
                    .unwrap_or(false);

            let name = args
                .front()
                .and_then(Value::as_string)
                .and_then(|s| s.to_str().ok())
                .map(|s| s.to_owned());
            let mut module = if untracked {
                None
            } else {
                name.as_ref()
                    .and_then(|name| Module::read(lua, name.clone()))
            };
            let result = require.call::<mlua::MultiValue>(args);
            if untracked && matches!(&result, Ok(values) if values.len() == 2) {
                module = name.and_then(|name| Module::read(lua, name));
            }

            // Lua returns loader data only on the first successful require.
            // Values supplied directly in package.loaded are not native exports.
            if let Some(module) = &module
                && module.native
                && let Ok(values) = &result
                && values.len() == 2
            {
                lua.app_data_mut::<Builtins>()
                    .unwrap()
                    .visit(values[0].clone(), module.signature.as_bytes(), &mut 0)
                    .ok();
            }

            // A later cached sibling can capture exports first loaded here.
            if untracked {
                return result;
            }

            // An opaque export cannot be inspected on a subsequent hit.
            let module = module.filter(|_| {
                result
                    .as_ref()
                    .ok()
                    .and_then(|values| values.front())
                    .is_some_and(|value| signature(lua, value.clone()).is_some())
            });

            super::record_module(lua, module);
            result
        })?,
    )?;

    lua.set_app_data(Builtins::capture(lua)?);
    Ok(())
}
