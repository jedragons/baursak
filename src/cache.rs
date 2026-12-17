pub(crate) mod files;
mod lua;
mod trace;

pub(crate) use lua::{Module, install};
use trace::record_module;
pub(crate) use trace::{ACTIVE, Call, Invocation, Scope, Trace};

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use mlua::{Error, FromLua, Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use crate::{builtins::fs::LuaPath, task::Task, taskfile::Taskfile};
use files::{Files, Patterns};

const SCHEMA: &str = "v2";

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Content,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Config {
    pub(crate) inputs: Vec<String>,
    pub(crate) outputs: Vec<String>,
    env: Vec<String>,
    hash: Mode,
}

impl FromLua for Config {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let table = Table::from_lua(value, lua)?;
        let mut config = Self::default();

        for pair in table.pairs::<String, Value>() {
            let (key, value) = pair?;
            match key.as_str() {
                "inputs" => config.inputs = LuaPath::glob_list(Table::from_lua(value, lua)?)?,
                "outputs" => config.outputs = LuaPath::glob_list(Table::from_lua(value, lua)?)?,
                "env" => config.env = lua.from_value(value)?,
                "hash" => config.hash = lua.from_value(value)?,
                _ => return Err(Error::runtime(format!("unknown cache field `{key}`"))),
            }
        }

        config.validate().map_err(Error::external)?;
        Ok(config)
    }
}

impl Config {
    fn validate(&self) -> io::Result<()> {
        if self.inputs.is_empty() && self.env.is_empty() {
            return Err(io::Error::other("expected inputs or env"));
        }

        for name in &self.env {
            if name.is_empty() || name.contains(['=', '\0', '*', '?', '[', ']']) {
                return Err(io::Error::other(
                    "expected exact environment variable names",
                ));
            }
        }

        Patterns::new(&self.inputs)?;
        Patterns::new(&self.outputs)?;
        Ok(())
    }
}

pub enum Lookup {
    Hit(Snapshot),
    Miss(Box<Pending>),
}

pub struct Pending {
    // Keep the lock across execution until the snapshot is saved or the command fails.
    _lock: File,
    path: PathBuf,
    cwd: PathBuf,
    inputs: Patterns,
    outputs: Patterns,
    mode: Mode,
    snapshot: Snapshot,
}

impl Config {
    pub async fn lookup(
        &self,
        taskfile: &Arc<Taskfile>,
        task: &Task,
        snapshot: Snapshot,
        force: bool,
    ) -> io::Result<Lookup> {
        let path = entry_path(taskfile, task)?;
        let lock = lock(&path).await?;
        let rerun = taskfile.rerun || force;

        let entry = Pending {
            _lock: lock,
            path,
            cwd: task.working_dir.clone(),
            inputs: Patterns::new(&self.inputs)?,
            outputs: Patterns::new(&self.outputs)?,
            mode: self.hash,
            snapshot,
        };

        let file = taskfile.clone();
        spawn_blocking(move || entry.check(rerun, Some(&file))).await?
    }
}

fn cache_dir(file: &Taskfile) -> PathBuf {
    file.directory.join(".baursak/cache").join(SCHEMA)
}

fn entry_path(file: &Taskfile, task: &Task) -> io::Result<PathBuf> {
    let key = digest((&file.path, &task.name))?;
    Ok(cache_dir(file).join(format!("{key}.json")))
}

// Exclude other processes while Lua can acquire nested cache entries.
// Parallel branches here share this lock: one may need a dependency that
// the other is already running. The last active Lua action releases it.
pub(crate) async fn lua_lock(file: &Taskfile) -> io::Result<Arc<File>> {
    let mut current = file.lua_lock.lock().await;
    if let Some(lock) = current.upgrade() {
        return Ok(lock);
    }

    let guard = Arc::new(lock(&cache_dir(file).join("lua")).await?);
    *current = Arc::downgrade(&guard);
    Ok(guard)
}

impl Pending {
    pub fn take_trace(&mut self) -> Trace {
        std::mem::take(&mut self.snapshot.trace)
    }

    fn check(mut self, rerun: bool, file: Option<&Taskfile>) -> io::Result<Lookup> {
        let previous = if rerun {
            None
        } else {
            Snapshot::load(&self.path)
        };

        let old = previous.as_ref().map(|(_, snapshot)| snapshot);
        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        let outputs = self.candidate_outputs(old, &inputs)?;

        let old_inputs = old.map(|snapshot| &snapshot.inputs);
        inputs.hash_all(&self.cwd, self.mode, old_inputs)?;
        self.snapshot.inputs = inputs;

        if let (Some((checksum, mut old)), Some(outputs)) = (previous, outputs)
            && self.is_hit(&old, outputs)?
            && file.is_none_or(|file| old.trace.valid(file, &self.snapshot.trace.calls))
        {
            self.snapshot.trace = old.trace;
            // Refresh changed timestamps, including those of nested outputs.
            if digest(&self.snapshot)? != checksum {
                self.snapshot.write(&self.path)?;
            }
            return Ok(Lookup::Hit(self.snapshot));
        }

        // Invalidate before spawning so failed or interrupted runs leave no entry.
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }

        Ok(Lookup::Miss(Box::new(self)))
    }

    // Check paths and sizes before reading file contents.
    fn candidate_outputs(
        &self,
        previous: Option<&Snapshot>,
        inputs: &Files,
    ) -> io::Result<Option<Files>> {
        let Some(old) = previous else {
            return Ok(None);
        };
        if self.snapshot.fingerprint != old.fingerprint || !inputs.same_sizes(&old.inputs) {
            return Ok(None);
        }

        let outputs = self.outputs.scan(&self.cwd)?;
        if !outputs.all_matched || !outputs.files.same_sizes(&old.outputs) {
            return Ok(None);
        }

        Ok(Some(outputs.files))
    }

    fn is_hit(&mut self, old: &Snapshot, mut outputs: Files) -> io::Result<bool> {
        if !self.snapshot.inputs.same_contents(&old.inputs) {
            return Ok(false);
        }
        if !outputs.verify_outputs(&self.cwd, self.mode, &old.outputs)? {
            return Ok(false);
        }

        self.snapshot.outputs = outputs;
        Ok(true)
    }

    pub async fn save(mut self: Box<Self>, trace: Trace) -> io::Result<Option<Snapshot>> {
        self.snapshot.trace = trace;
        spawn_blocking(move || self.save_if_stable()).await?
    }

    fn save_if_stable(mut self) -> io::Result<Option<Snapshot>> {
        let mut outputs = self.outputs.scan(&self.cwd)?;
        if !outputs.all_matched {
            return Ok(None);
        }
        outputs.files.hash_all(&self.cwd, self.mode, None)?;

        // A command may have changed its own inputs while producing the outputs.
        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        if !inputs.same_stamps(&self.snapshot.inputs) {
            return Ok(None);
        }

        if self.mode == Mode::Content {
            inputs.hash_all(&self.cwd, self.mode, None)?;
            if inputs != self.snapshot.inputs {
                return Ok(None);
            }
        }

        self.snapshot.outputs = outputs.files;
        self.snapshot.write(&self.path)?;
        Ok(Some(self.snapshot))
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Snapshot {
    fingerprint: String,
    trace: Trace,
    inputs: Files,
    outputs: Files,
}

impl Snapshot {
    pub fn from_trace(fingerprint: String, trace: Trace) -> Self {
        Self {
            fingerprint,
            trace,
            ..Self::default()
        }
    }

    fn load(path: &Path) -> Option<(String, Self)> {
        let data = fs::read(path).ok()?;
        let (checksum, snapshot): (String, Self) = serde_json::from_slice(&data).ok()?;

        if checksum != digest(&snapshot).ok()? {
            return None;
        }

        Some((checksum, snapshot))
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let temp = path.with_extension("tmp");
        let bytes = serde_json::to_vec(&(digest(self)?, self))?;
        fs::write(&temp, bytes)?;
        fs::rename(temp, path)
    }
}

// JSON tuples frame variable-length fields, including optional and empty values.
// Maps must be ordered. Only the resulting digest goes into the snapshot.
fn digest(value: impl Serialize) -> io::Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(&value)?).to_string())
}

// Never occupy a blocking-pool thread waiting for another task's lock.
// That task may itself need the pool to finish saving.
async fn lock(path: &Path) -> io::Result<File> {
    let lock_path = path.with_extension("lock");
    let file = spawn_blocking(move || {
        fs::create_dir_all(lock_path.parent().unwrap())?;
        File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)
    })
    .await??;

    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(30)).await,
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use files::HASHED_BYTES;
    use std::env;

    #[test]
    fn unchanged_large_output_skips_content_reads_only_in_auto() {
        let cwd = env::temp_dir().join(format!("bk-io-{}", std::process::id()));
        fs::create_dir_all(&cwd).unwrap();
        let size = 32 * 1024 * 1024;
        let output = cwd.join("artifact");
        File::create(&output).unwrap().set_len(size).unwrap();
        let input = cwd.join("source");
        fs::write(&input, "a").unwrap();

        let entry = |mode| Pending {
            _lock: File::create(cwd.join("lock")).unwrap(),
            path: cwd.join("entry.json"),
            cwd: cwd.clone(),
            inputs: Patterns::new(&["source".into()]).unwrap(),
            outputs: Patterns::new(&["artifact".into()]).unwrap(),
            mode,
            snapshot: Snapshot {
                fingerprint: "key".into(),
                trace: Trace::default(),
                inputs: Files::default(),
                outputs: Files::default(),
            },
        };

        let Lookup::Miss(initial) = entry(Mode::Auto).check(true, None).unwrap() else {
            panic!("expected a cold cache");
        };
        initial.save_if_stable().unwrap();
        assert_eq!(HASHED_BYTES.take(), size + 1);

        let check = |mode| entry(mode).check(false, None).unwrap();
        assert!(matches!(check(Mode::Auto), Lookup::Hit(_)));
        assert_eq!(HASHED_BYTES.take(), 0);

        File::options()
            .write(true)
            .open(&output)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_234_567_890))
            .unwrap();
        assert!(matches!(check(Mode::Auto), Lookup::Hit(_)));
        assert_eq!(HASHED_BYTES.take(), size);

        assert!(matches!(check(Mode::Auto), Lookup::Hit(_)));
        assert_eq!(HASHED_BYTES.take(), 0);

        assert!(matches!(check(Mode::Content), Lookup::Hit(_)));
        assert_eq!(HASHED_BYTES.take(), size + 1);

        fs::write(&input, "b").unwrap();
        assert!(matches!(check(Mode::Content), Lookup::Miss(_)));
        assert_eq!(HASHED_BYTES.take(), 1);
        fs::remove_dir_all(cwd).unwrap();
    }
}
