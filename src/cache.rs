mod depfile;
pub(crate) mod files;
mod lua;
mod trace;

pub(crate) use lua::{Module, install, signature};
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
use depfile::Depfile;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    depfile: Option<PathBuf>,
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
                "depfile" => config.depfile = Some(LuaPath::from_lua(value, lua)?.0),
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
        if self.inputs.is_empty() && self.env.is_empty() && self.depfile.is_none() {
            return Err(io::Error::other("expected inputs or env or depfile"));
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
    explain_task: Option<String>,
    path: PathBuf,
    cwd: PathBuf,
    depfile: Option<Depfile>,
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
        bypass: Option<&'static str>,
    ) -> io::Result<Lookup> {
        let path = entry_path(taskfile, task)?;
        let lock = lock(&path).await?;

        let entry = Pending {
            _lock: lock,
            explain_task: taskfile
                .options
                .explain
                .then(|| crate::workspace::output::task_name(&task.name)),
            path,
            cwd: taskfile.directory.clone(),
            depfile: self
                .depfile
                .as_ref()
                .map(|p| Depfile::new(taskfile.directory.join(p))),
            inputs: Patterns::new(&self.inputs)?,
            outputs: Patterns::new(&self.outputs)?,
            mode: self.hash,
            snapshot,
        };

        let file = taskfile.clone();
        spawn_blocking(move || entry.check(bypass, Some(&file))).await?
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

    pub fn explain(&self, message: impl std::fmt::Display) {
        if let Some(task) = &self.explain_task {
            eprintln!("[cache] {task}: {message}");
        }
    }

    fn check(
        mut self,
        bypass: Option<&'static str>,
        file: Option<&Taskfile>,
    ) -> io::Result<Lookup> {
        let previous = match bypass {
            Some(reason) => Err(reason),
            None => Snapshot::load(&self.path),
        };

        // Even a miss needs all input hashes for the next snapshot.
        let old_inputs = previous.as_ref().ok().map(|(_, old)| &old.inputs);
        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        inputs.hash_all(&self.cwd, self.mode, old_inputs)?;
        self.snapshot.inputs = inputs;

        let (checksum, mut old) = match previous {
            Ok(entry) => entry,
            Err(reason) => return self.miss(reason),
        };
        if let Some(reason) = self.miss_reason(&mut old, file)? {
            return self.miss(reason);
        }

        self.snapshot.discovered = old.discovered;
        self.snapshot.trace = old.trace;
        // Refresh changed timestamps, including those of nested outputs.
        if digest(&self.snapshot)? != checksum {
            self.snapshot.write(&self.path)?;
        }

        self.explain("hit");
        Ok(Lookup::Hit(self.snapshot))
    }

    fn miss(mut self, reason: &'static str) -> io::Result<Lookup> {
        // Invalidate before spawning so failed or interrupted runs leave no entry.
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }

        if let Some(depfile) = &mut self.depfile {
            depfile.before_run();
        }

        self.explain(format_args!("miss ({reason})"));
        Ok(Lookup::Miss(Box::new(self)))
    }

    fn miss_reason(
        &mut self,
        old: &mut Snapshot,
        file: Option<&Taskfile>,
    ) -> io::Result<Option<&'static str>> {
        if self.snapshot.fingerprint != old.fingerprint {
            return Ok(Some("task, arguments or environment changed"));
        }
        if !self.snapshot.inputs.same_contents(&old.inputs) {
            return Ok(Some("inputs changed"));
        }

        if !old.discovered.refresh(&self.cwd, self.mode)? {
            return Ok(Some("depfile inputs changed or missing"));
        }

        let mut outputs = self.outputs.scan(&self.cwd)?;
        if !outputs.all_matched {
            return Ok(Some("missing output"));
        }
        if !outputs.files.same_sizes(&old.outputs)
            || !outputs
                .files
                .verify_contents(&self.cwd, self.mode, &old.outputs)?
        {
            return Ok(Some("outputs changed"));
        }
        if let Some(file) = file
            && !old.trace.valid(file, &self.snapshot.trace.calls)
        {
            return Ok(Some("dependency or module changed"));
        }

        self.snapshot.outputs = outputs.files;
        Ok(None)
    }

    pub async fn discover(&mut self) -> io::Result<bool> {
        let Some(depfile) = self.depfile.take() else {
            return Ok(true);
        };

        let cwd = self.cwd.clone();
        let mut paths = spawn_blocking(move || depfile.read(&cwd)).await??;

        // Static inputs are already hashed and watched, including discovery sources.
        paths.retain(|path| {
            path.strip_prefix(&self.cwd)
                .ok()
                .and_then(|relative| self.snapshot.inputs.stamp(relative))
                .is_none()
        });

        if paths.is_empty() {
            return Ok(true);
        }

        if crate::watch::active() {
            for path in &paths {
                crate::watch::file(path);
            }
        }

        let files =
            spawn_blocking(move || Files::literals(paths.iter().map(PathBuf::as_path))).await??;
        let Some(files) = files else {
            self.explain("not saved (missing depfile input)");
            return Ok(false);
        };

        self.snapshot.discovered = files;
        Ok(true)
    }

    pub async fn save(mut self: Box<Self>, trace: Trace) -> io::Result<Option<Snapshot>> {
        self.snapshot.trace = trace;
        spawn_blocking(move || self.save_if_stable()).await?
    }

    fn save_if_stable(mut self) -> io::Result<Option<Snapshot>> {
        let mut outputs = self.outputs.scan(&self.cwd)?;
        if !outputs.all_matched {
            self.explain("not saved (missing output)");
            return Ok(None);
        }
        outputs.files.hash_all(&self.cwd, self.mode, None)?;
        self.snapshot
            .discovered
            .hash_all(&self.cwd, self.mode, None)?;

        // A command may have changed its own inputs while producing the outputs.
        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        if !inputs.same_stamps(&self.snapshot.inputs) {
            self.explain("not saved (inputs changed during execution)");
            return Ok(None);
        }

        if self.mode == Mode::Content {
            inputs.hash_all(&self.cwd, self.mode, None)?;
            if inputs != self.snapshot.inputs {
                self.explain("not saved (inputs changed during execution)");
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
    #[serde(default, skip_serializing_if = "Files::is_empty")]
    discovered: Files,
    pub(crate) outputs: Files,
}

impl Snapshot {
    pub fn from_trace(fingerprint: String, trace: Trace) -> Self {
        Self {
            fingerprint,
            trace,
            ..Self::default()
        }
    }

    fn load(path: &Path) -> Result<(String, Self), &'static str> {
        let data = fs::read(path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "no previous entry",
            _ => "unreadable entry",
        })?;
        let (checksum, snapshot): (String, Self) =
            serde_json::from_slice(&data).map_err(|_| "invalid entry")?;

        if checksum != digest(&snapshot).map_err(|_| "invalid entry")? {
            return Err("invalid entry");
        }

        Ok((checksum, snapshot))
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
pub(crate) async fn lock(path: &Path) -> io::Result<File> {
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
    fn discovered_files_reuse_hashes_only_in_auto() {
        let cwd = env::temp_dir();
        let path = cwd.join(format!("bk-header-{}", std::process::id()));
        fs::write(&path, "abc").unwrap();

        let mut files = Files::literals(std::iter::once(path.as_path()))
            .unwrap()
            .unwrap();
        files.hash_all(&cwd, Mode::Auto, None).unwrap();
        assert_eq!(HASHED_BYTES.take(), 3);

        assert!(files.refresh(&cwd, Mode::Auto).unwrap());
        assert_eq!(HASHED_BYTES.take(), 0);

        assert!(files.refresh(&cwd, Mode::Content).unwrap());
        assert_eq!(HASHED_BYTES.take(), 3);
        fs::remove_file(path).unwrap();
    }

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
            explain_task: None,
            path: cwd.join("entry.json"),
            cwd: cwd.clone(),
            depfile: None,
            inputs: Patterns::new(&["source".into()]).unwrap(),
            outputs: Patterns::new(&["artifact".into()]).unwrap(),
            mode,
            snapshot: Snapshot {
                fingerprint: "key".into(),
                trace: Trace::default(),
                inputs: Files::default(),
                discovered: Files::default(),
                outputs: Files::default(),
            },
        };

        let Lookup::Miss(initial) = entry(Mode::Auto).check(Some("--rerun"), None).unwrap() else {
            panic!("expected a cold cache");
        };
        initial.save_if_stable().unwrap();
        assert_eq!(HASHED_BYTES.take(), size + 1);

        let check = |mode| entry(mode).check(None, None).unwrap();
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
