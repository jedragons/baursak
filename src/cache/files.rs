use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::Mode;

pub struct Patterns {
    roots: BTreeSet<PathBuf>,
    include: GlobSet,
    exclude: GlobSet,
}

impl Patterns {
    pub fn new(patterns: &[String]) -> io::Result<Self> {
        let mut roots = BTreeSet::new();
        let mut include = GlobSetBuilder::new();
        let mut exclude = GlobSetBuilder::new();

        for pattern in patterns {
            let parts = pattern_parts(pattern)?;
            let glob = GlobBuilder::new(&parts.join("/"))
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .map_err(io::Error::other)?;

            if pattern.starts_with('!') {
                exclude.add(glob);
                continue;
            }

            include.add(glob);

            // Start at the literal prefix so src/** never scans target/.
            let prefix: PathBuf = parts
                .into_iter()
                .take_while(|part| !part.contains(['*', '?', '[', '{']))
                .collect();

            if prefix.ancestors().any(|parent| roots.contains(parent)) {
                continue;
            }

            roots.retain(|root: &PathBuf| !root.starts_with(&prefix));
            roots.insert(prefix);
        }

        if !patterns.is_empty() && roots.is_empty() {
            return Err(io::Error::other("expected a positive cache pattern"));
        }

        Ok(Self {
            roots,
            include: include.build().map_err(io::Error::other)?,
            exclude: exclude.build().map_err(io::Error::other)?,
        })
    }

    pub fn matches_path(&self, path: &Path) -> bool {
        self.include.is_match(path) && !self.exclude.is_match(path)
    }

    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(PathBuf::as_path)
    }

    pub fn scan(&self, cwd: &Path) -> io::Result<Scan> {
        let mut files = Files::default();
        let mut matched = vec![false; self.include.len()];

        for prefix in &self.roots {
            let root = cwd.join(prefix);
            if !root.try_exists()? {
                continue;
            }

            let entries = WalkDir::new(root)
                .follow_root_links(false)
                .into_iter()
                .filter_entry(|entry| !is_cache(entry.path()));

            for entry in entries {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }

                let relative = entry.path().strip_prefix(cwd).unwrap();
                let indices = self.include.matches(relative);
                if indices.is_empty() || self.exclude.is_match(relative) {
                    continue;
                }

                for index in indices {
                    matched[index] = true;
                }

                let record = Record {
                    stamp: Stamp::read(entry.path())?,
                    digest: String::new(),
                };
                files.entries.insert(relative.to_owned(), record);
            }
        }

        Ok(Scan {
            files,
            all_matched: matched.into_iter().all(|found| found),
        })
    }
}

fn pattern_parts(pattern: &str) -> io::Result<Vec<&str>> {
    let mut parts = Vec::new();
    let path = pattern.strip_prefix('!').unwrap_or(pattern);

    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str().unwrap()),
            Component::CurDir => continue,
            _ => {
                return Err(io::Error::other(format!(
                    "expected relative cache pattern: {pattern}"
                )));
            }
        }
    }

    if parts.is_empty() || pattern.contains('\0') {
        return Err(io::Error::other("empty or invalid cache pattern"));
    }
    Ok(parts)
}

pub(crate) fn is_cache(path: &Path) -> bool {
    path.ancestors().any(|p| p.ends_with(".baursak/cache"))
}

pub struct Scan {
    pub files: Files,
    pub all_matched: bool,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Files {
    entries: BTreeMap<PathBuf, Record>,
}

impl Files {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.entries.keys().map(PathBuf::as_path)
    }

    pub fn literals<'a>(paths: impl Iterator<Item = &'a Path>) -> io::Result<Option<Self>> {
        let mut files = Self::default();
        for path in paths {
            if !path.is_file() {
                return Ok(None);
            }

            let record = Record {
                stamp: Stamp::read(path)?,
                digest: String::new(),
            };
            files.entries.insert(path.to_owned(), record);
        }

        Ok(Some(files))
    }

    pub fn refresh(&mut self, cwd: &Path, mode: Mode) -> io::Result<bool> {
        let Some(mut files) = Self::literals(self.paths())? else {
            return Ok(false);
        };

        if !files.same_sizes(self) || !files.verify_contents(cwd, mode, self)? {
            return Ok(false);
        }

        *self = files;
        Ok(true)
    }

    fn matches(&self, previous: &Self, equal: impl Fn(&Record, &Record) -> bool) -> bool {
        self.entries.len() == previous.entries.len()
            && self
                .entries
                .iter()
                .zip(&previous.entries)
                .all(|((path, record), (old_path, old))| path == old_path && equal(record, old))
    }

    pub fn stamp(&self, path: &Path) -> Option<&Stamp> {
        self.entries.get(path).map(|file| &file.stamp)
    }

    pub fn changed_paths<'a>(&'a self, old: &'a Self) -> impl Iterator<Item = &'a Path> {
        self.entries
            .keys()
            .chain(old.entries.keys())
            .filter(|path| self.stamp(path) != old.stamp(path))
            .map(PathBuf::as_path)
    }

    pub fn same_sizes(&self, previous: &Self) -> bool {
        self.matches(previous, |new, old| new.stamp.size == old.stamp.size)
    }

    pub fn same_stamps(&self, previous: &Self) -> bool {
        self.matches(previous, |new, old| new.stamp == old.stamp)
    }

    // Even on a miss we need every input digest for the next snapshot.
    pub fn hash_all(&mut self, cwd: &Path, mode: Mode, previous: Option<&Self>) -> io::Result<()> {
        for (path, record) in &mut self.entries {
            let old = previous.and_then(|files| files.entries.get(path));
            record.hash(cwd, path, mode, old)?;
        }
        Ok(())
    }

    pub fn has_digests(&self) -> bool {
        self.entries
            .values()
            .all(|record| !record.digest.is_empty())
    }

    pub fn same_contents(&self, previous: &Self) -> bool {
        self.matches(previous, |new, old| new.digest == old.digest)
    }

    // A changed file forces a run, so stop reading at the first difference.
    pub fn verify_contents(&mut self, cwd: &Path, mode: Mode, previous: &Self) -> io::Result<bool> {
        for (path, record) in &mut self.entries {
            let Some(old) = previous.entries.get(path) else {
                return Ok(false);
            };

            record.hash(cwd, path, mode, Some(old))?;
            if record.digest != old.digest {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Record {
    stamp: Stamp,
    digest: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Stamp {
    size: u64,
    #[cfg(unix)]
    modified: (i64, i64),
    #[cfg(not(unix))]
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: std::time::SystemTime,
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        let metadata = fs::metadata(path)?;
        Ok(Self {
            size: metadata.len(),
            #[cfg(unix)]
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            #[cfg(not(unix))]
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
            #[cfg(windows)]
            created: metadata.created()?,
        })
    }
}

impl Record {
    fn hash(
        &mut self,
        cwd: &Path,
        path: &Path,
        mode: Mode,
        previous: Option<&Self>,
    ) -> io::Result<()> {
        if mode == Mode::Auto
            && let Some(old) = previous
            && old.stamp == self.stamp
        {
            self.digest.clone_from(&old.digest);
            return Ok(());
        }

        let path = cwd.join(path);
        let mut hasher = blake3::Hasher::new();
        let bytes = io::copy(&mut File::open(&path)?, &mut hasher)?;
        #[cfg(test)]
        HASHED_BYTES.with(|n| n.set(n.get() + bytes));

        if bytes != self.stamp.size || Stamp::read(&path)? != self.stamp {
            return Err(io::Error::other(format!(
                "file changed while hashing {path:?}"
            )));
        }

        self.digest = hasher.finalize().to_string();
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static HASHED_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
