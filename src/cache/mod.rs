mod files;

use std::{
    collections::BTreeMap,
    env,
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use crate::{
    shell,
    task::{Task, TaskArgs},
    taskfile::Taskfile,
};
use files::{Files, Patterns};

const SCHEMA: &str = "v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Content,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    inputs: Vec<String>,
    outputs: Vec<String>,
    env: Vec<String>,
    hash: Mode,
}

impl Config {
    pub fn validate(&self) -> io::Result<()> {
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
    Hit,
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
        taskfile: &Taskfile,
        task: &Task,
        command: &str,
        args: &TaskArgs,
    ) -> io::Result<Lookup> {
        let key = digest((&taskfile.path, &task.name))?;
        let path = taskfile
            .directory
            .join(".baursak/cache")
            .join(SCHEMA)
            .join(format!("{key}.json"));
        let lock = lock(&path).await?;
        let fingerprint = self.fingerprint(taskfile, task, command, args)?;
        let rerun = taskfile.rerun;
        let entry = Pending {
            _lock: lock,
            path,
            cwd: task.working_dir.clone(),
            inputs: Patterns::new(&self.inputs)?,
            outputs: Patterns::new(&self.outputs)?,
            mode: self.hash,
            snapshot: Snapshot {
                fingerprint,
                inputs: Files::default(),
                outputs: Files::default(),
            },
        };

        spawn_blocking(move || entry.check(rerun)).await?
    }

    fn fingerprint(
        &self,
        taskfile: &Taskfile,
        task: &Task,
        command: &str,
        args: &TaskArgs,
    ) -> io::Result<String> {
        let mut environment = BTreeMap::new();
        for name in &self.env {
            let value = env::var_os(name).map(|value| value.into_encoded_bytes());
            environment.insert(name, value);
        }

        // Keep arguments and environment values out of the stored snapshot.
        let shell = shell::shell_path().as_os_str();
        digest((
            SCHEMA,
            env!("CARGO_PKG_VERSION"),
            env::consts::OS,
            env::consts::ARCH,
            shell.as_encoded_bytes(),
            (&taskfile.path, &task.name),
            taskfile.digest.as_bytes(),
            command,
            args,
            &task.working_dir,
            self,
            environment,
        ))
    }
}

impl Pending {
    fn check(mut self, rerun: bool) -> io::Result<Lookup> {
        let previous = if rerun {
            None
        } else {
            Snapshot::load(&self.path)
        };

        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        let outputs = self.candidate_outputs(previous.as_ref(), &inputs)?;

        let old_inputs = previous.as_ref().map(|snapshot| &snapshot.inputs);
        inputs.hash_all(&self.cwd, self.mode, old_inputs)?;
        self.snapshot.inputs = inputs;

        if let (Some(old), Some(outputs)) = (previous, outputs)
            && self.is_hit(&old, outputs)?
        {
            // Refresh changed timestamps so the next auto hit can skip reading the files.
            if self.snapshot != old {
                self.snapshot.write(&self.path)?;
            }
            return Ok(Lookup::Hit);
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

    pub async fn save(self: Box<Self>) -> io::Result<()> {
        spawn_blocking(move || self.save_if_stable()).await?
    }

    fn save_if_stable(mut self) -> io::Result<()> {
        let mut outputs = self.outputs.scan(&self.cwd)?;
        if !outputs.all_matched {
            return Ok(());
        }
        outputs.files.hash_all(&self.cwd, self.mode, None)?;

        // A command may have changed its own inputs while producing the outputs.
        let mut inputs = self.inputs.scan(&self.cwd)?.files;
        if !inputs.same_stamps(&self.snapshot.inputs) {
            return Ok(());
        }
        if self.mode == Mode::Content {
            inputs.hash_all(&self.cwd, self.mode, None)?;
            if inputs != self.snapshot.inputs {
                return Ok(());
            }
        }

        self.snapshot.outputs = outputs.files;
        self.snapshot.write(&self.path)
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Snapshot {
    fingerprint: String,
    inputs: Files,
    outputs: Files,
}

impl Snapshot {
    fn load(path: &Path) -> Option<Self> {
        let data = fs::read(path).ok()?;
        let (checksum, snapshot): (String, Self) = serde_json::from_slice(&data).ok()?;
        if checksum != digest(&snapshot).ok()? {
            return None;
        }
        Some(snapshot)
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
                inputs: Files::default(),
                outputs: Files::default(),
            },
        };

        let Lookup::Miss(initial) = entry(Mode::Auto).check(true).unwrap() else {
            panic!("expected a cold cache");
        };
        initial.save_if_stable().unwrap();
        assert_eq!(HASHED_BYTES.take(), size + 1);

        let check = |mode| entry(mode).check(false).unwrap();
        assert!(matches!(check(Mode::Auto), Lookup::Hit));
        assert_eq!(HASHED_BYTES.take(), 0);

        File::options()
            .write(true)
            .open(&output)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_234_567_890))
            .unwrap();
        assert!(matches!(check(Mode::Auto), Lookup::Hit));
        assert_eq!(HASHED_BYTES.take(), size);

        assert!(matches!(check(Mode::Auto), Lookup::Hit));
        assert_eq!(HASHED_BYTES.take(), 0);

        assert!(matches!(check(Mode::Content), Lookup::Hit));
        assert_eq!(HASHED_BYTES.take(), size + 1);

        fs::write(&input, "b").unwrap();
        assert!(matches!(check(Mode::Content), Lookup::Miss(_)));
        assert_eq!(HASHED_BYTES.take(), 1);
        fs::remove_dir_all(cwd).unwrap();
    }
}
