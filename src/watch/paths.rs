use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::{
    cache::files::{Files, Patterns, Stamp, is_cache},
    task::Task,
};

use super::Changes;

// Filesystem events are hints. Compare metadata after a burst so a rename,
// a directory move and an editor's atomic save have the same semantics.
pub struct Paths {
    watcher: RecommendedWatcher,
    directories: HashMap<PathBuf, RecursiveMode>,
    files: HashMap<PathBuf, Option<Stamp>>,
    tasks: HashMap<String, TaskPaths>,
    missing: HashSet<PathBuf>,
}

struct TaskPaths {
    cwd: PathBuf,
    parents: HashSet<String>,
    explicit: Globs,
    inputs: Globs,
    outputs: Globs,
    writers: usize,
    executed: bool,
}

struct Globs {
    patterns: Patterns,
    files: Files,
}

impl Globs {
    fn new(paths: &mut Paths, cwd: &Path, patterns: &[String]) -> io::Result<Self> {
        let patterns = Patterns::new(patterns)?;

        for root in patterns.roots() {
            let path = cwd.join(root);
            if path.is_dir() {
                paths.directory(&path, RecursiveMode::Recursive)?;
            } else if !path.exists() {
                paths.missing.insert(path.clone());
            }

            // Watch the parent as well, including when a root doesn't exist yet.
            if path != cwd
                && let Some(parent) = path.parent()
            {
                paths.directory(parent, RecursiveMode::NonRecursive)?;
            }
        }

        let files = patterns.scan(cwd)?.files;
        Ok(Self { patterns, files })
    }

    fn changed(&self, cwd: &Path, paths: &Paths) -> io::Result<bool> {
        let current = self.patterns.scan(cwd)?.files;
        Ok(current
            .changed_paths(&self.files)
            .any(|path| !paths.generated(&cwd.join(path), current.stamp(path))))
    }
}

impl Paths {
    pub fn new(tx: mpsc::Sender<()>) -> io::Result<Self> {
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            match event {
                Ok(event) if event.kind.is_access() => return,
                Ok(event) if !event.paths.is_empty() && event.paths.iter().all(|p| is_cache(p)) => {
                    return;
                }
                Err(error) => eprintln!("watch error: {error}"),
                _ => {}
            }

            // One outstanding wakeup is enough regardless of the size of the burst.
            let _ = tx.try_send(());
        })
        .map_err(io::Error::other)?;

        Ok(Self {
            watcher,
            directories: HashMap::new(),
            files: HashMap::new(),
            tasks: HashMap::new(),
            missing: HashSet::new(),
        })
    }

    fn directory(&mut self, path: &Path, mut mode: RecursiveMode) -> io::Result<()> {
        let mut dir = path;
        while !dir.is_dir() {
            dir = dir
                .parent()
                .ok_or_else(|| io::Error::other("missing watch root"))?;
            mode = RecursiveMode::Recursive;
        }

        if self.directories.iter().any(|(root, registered)| {
            (*registered == RecursiveMode::Recursive && dir.starts_with(root))
                || (dir == root && *registered == mode)
        }) {
            return Ok(());
        }

        self.watcher.watch(dir, mode).map_err(io::Error::other)?;
        self.directories.insert(dir.to_owned(), mode);
        Ok(())
    }

    pub fn file(&mut self, path: &Path) -> io::Result<()> {
        let path = std::path::absolute(path)?;
        if self.files.contains_key(&path) {
            return Ok(());
        }

        if let Some(parent) = path.parent() {
            self.directory(parent, RecursiveMode::NonRecursive)?;
        }

        let stamp = Stamp::read(&path).ok();
        self.files.insert(path, stamp);
        Ok(())
    }

    pub fn task(&mut self, task: &Task, parents: &[String]) -> io::Result<()> {
        if let Some(paths) = self.tasks.get_mut(&task.name) {
            paths.parents.extend(parents.iter().cloned());
            return Ok(());
        }

        let cwd = &task.working_dir;
        let config = task.cache.as_ref();
        let paths = TaskPaths {
            cwd: cwd.clone(),
            parents: parents.iter().cloned().collect(),
            explicit: Globs::new(self, cwd, &task.watch.patterns)?,
            inputs: Globs::new(self, cwd, config.map_or(&[], |c| c.inputs.as_slice()))?,
            outputs: Globs::new(self, cwd, config.map_or(&[], |c| c.outputs.as_slice()))?,
            writers: 0,
            executed: false,
        };

        self.tasks.insert(task.name.clone(), paths);
        Ok(())
    }

    // Cache lookup and save already hashed these files, including content
    // mode. Keep the digests alongside the corresponding watch stamps.
    pub fn outputs(&mut self, name: &str, files: &Files) {
        if let Some(task) = self.tasks.get_mut(name)
            && task.outputs.files.same_stamps(files)
        {
            task.outputs.files = files.clone();
        }
    }

    pub fn dependency_outputs(
        &self,
    ) -> impl Iterator<Item = (String, PathBuf, Option<Files>, bool)> + '_ {
        self.tasks
            .iter()
            .filter(|(_, paths)| !paths.parents.is_empty())
            .map(|(name, paths)| {
                let outputs = paths
                    .outputs
                    .patterns
                    .roots()
                    .next()
                    .map(|_| paths.outputs.files.clone());
                (name.clone(), paths.cwd.clone(), outputs, paths.executed)
            })
    }

    pub fn start_write(&mut self, name: &str) {
        if let Some(task) = self.tasks.get_mut(name) {
            task.writers += 1;
            task.executed = true;
        }
    }

    pub fn finish_write(&mut self, name: &str) -> io::Result<()> {
        if let Some(task) = self.tasks.get_mut(name) {
            task.writers = task.writers.saturating_sub(1);

            // Events for our own outputs can arrive after the process has exited.
            task.outputs.files = task.outputs.patterns.scan(&task.cwd)?.files;
        }
        Ok(())
    }

    // An output may also match a broad watch glob or a downstream input.
    // Ignore it only while being written or while it matches the saved result.
    fn generated(&self, path: &Path, stamp: Option<&Stamp>) -> bool {
        self.tasks.values().any(|task| {
            let Ok(relative) = path.strip_prefix(&task.cwd) else {
                return false;
            };

            task.outputs.patterns.matches_path(relative)
                && (task.writers > 0 || task.outputs.files.stamp(relative) == stamp)
        })
    }

    pub fn changes(&mut self) -> io::Result<Changes> {
        for root in std::mem::take(&mut self.missing) {
            if root.is_dir() {
                self.directory(&root, RecursiveMode::Recursive)?;
            } else if !root.exists() {
                self.missing.insert(root);
            }
        }

        let mut changes = Changes::default();
        for (path, previous) in &mut self.files {
            let current = Stamp::read(path).ok();
            if *previous != current {
                *previous = current;
                changes.pending = true;
            }
        }

        for (name, task) in &self.tasks {
            if task.explicit.changed(&task.cwd, self)? {
                changes.pending = true;
                changes.force.insert(name.clone());
                // Cached ancestors must enter their Lua actions to reach run().
                changes.force.extend(task.parents.iter().cloned());
            }

            changes.pending |= task.inputs.changed(&task.cwd, self)?;
            if task.writers == 0 {
                changes.pending |= task.outputs.changed(&task.cwd, self)?;
            }
        }

        Ok(changes)
    }
}
