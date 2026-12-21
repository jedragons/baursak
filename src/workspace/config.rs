use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use globset::GlobBuilder;
use mlua::{Lua, LuaSerdeExt};
use serde::Deserialize;
use walkdir::WalkDir;

use super::BAURSAK_FILES;
use crate::{cache::files::Patterns, errors::WorkspaceError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    members: Vec<String>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
}

pub struct Config {
    pub root: PathBuf,
    members: Patterns,
    aliases: BTreeMap<String, String>,
}

fn invalid(message: impl ToString) -> WorkspaceError {
    WorkspaceError::Config(message.to_string())
}

fn marker(dir: &Path) -> Option<PathBuf> {
    super::BAURSAK_DIRS
        .iter()
        .map(|name| dir.join(name).join("workspace.lua"))
        .find(|path| path.is_file())
}

fn taskfile(dir: &Path) -> bool {
    BAURSAK_FILES.iter().any(|name| dir.join(name).is_file())
}

impl Config {
    pub async fn find(start: &Path) -> Result<Option<Self>, WorkspaceError> {
        for dir in start.ancestors() {
            if let Some(path) = marker(dir) {
                crate::watch::file(&path);
                let source = tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|e| WorkspaceError::ReadingScript(e, path.clone()))?;
                let lua = Lua::new();
                crate::taskfile::configure_lua(&lua).map_err(invalid)?;
                let settings: Settings = lua
                    .load(source)
                    .set_name(format!("@{}", path.display()))
                    .eval_async()
                    .await
                    .and_then(|value| lua.from_value(value))
                    .map_err(|e| invalid(format!("{}: {e}", path.display())))?;

                let config = Config {
                    root: dir.to_owned(),
                    members: Patterns::new(&settings.members).map_err(invalid)?,
                    aliases: settings.aliases,
                };
                for (alias, target) in &config.aliases {
                    if alias.is_empty()
                        || !alias
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
                        || dir.join(alias).is_dir()
                        || !config.is_member(Path::new(target))
                    {
                        return Err(invalid(format!(
                            "invalid or conflicting workspace alias {alias:?} for {target:?}"
                        )));
                    }
                }
                return Ok(Some(config));
            }
        }
        Ok(None)
    }

    // Only directories with taskfiles count. A nested marker owns its subtree.
    pub fn is_member(&self, relative: &Path) -> bool {
        if relative.as_os_str().is_empty() {
            return taskfile(&self.root);
        }
        if !self.members.matches_path(relative) {
            return false;
        }
        let mut dir = self.root.clone();
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return false;
            };
            dir.push(name);
            if dir.is_symlink() || marker(&dir).is_some() {
                return false;
            }
        }
        taskfile(&dir)
    }

    pub fn projects(&self) -> Result<BTreeSet<PathBuf>, WorkspaceError> {
        let mut projects = BTreeSet::new();
        for prefix in self.members.roots() {
            let base = self.root.join(prefix);
            if !base.is_dir() {
                continue;
            }

            let entries = WalkDir::new(&base)
                .follow_root_links(false)
                .into_iter()
                .filter_entry(|entry| {
                    let dir = entry.path();
                    entry.file_type().is_dir()
                        && (dir == self.root
                            || (!matches!(
                                entry.file_name().to_str(),
                                Some(".git" | ".baursak" | "baursak")
                            ) && marker(dir).is_none()))
                });
            for entry in entries {
                let entry = entry.map_err(invalid)?;
                let relative = entry.path().strip_prefix(&self.root).unwrap();
                if !relative.as_os_str().is_empty() && self.is_member(relative) {
                    projects.insert(relative.to_owned());
                }
            }
        }
        Ok(projects)
    }

    pub fn nearest(&self, from: &Path) -> PathBuf {
        from.strip_prefix(&self.root)
            .ok()
            .and_then(|path| path.ancestors().find(|ancestor| self.is_member(ancestor)))
            .unwrap_or(Path::new(""))
            .to_owned()
    }

    pub fn select(&self, from: &Path, selector: &str) -> Result<Selection, WorkspaceError> {
        let mut relative = PathBuf::new();
        let path = if let Some(absolute) = selector.strip_prefix("//") {
            let (first, rest) = absolute.split_once('/').unwrap_or((absolute, ""));
            if let Some(expanded) = self.aliases.get(first) {
                // Use native separators so aliases and glob workers share cache keys.
                relative.extend(Path::new(expanded).components());
                rest
            } else {
                absolute
            }
        } else {
            relative = self.nearest(from);
            selector
        };

        for component in Path::new(path).components() {
            match component {
                Component::Normal(name) => relative.push(name),
                Component::CurDir => (),
                Component::ParentDir if relative.pop() => (),
                _ => return Err(invalid(format!("path escapes workspace: {selector}"))),
            }
        }

        let pattern = label(&relative);
        let wildcard = pattern.contains(['*', '?', '[', '{']);
        let dirs = if wildcard {
            let matcher = GlobBuilder::new(&pattern)
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .map_err(invalid)?
                .compile_matcher();
            self.projects()?
                .into_iter()
                .filter(|dir| matcher.is_match(dir))
                .collect()
        } else if self.is_member(&relative) {
            vec![relative]
        } else {
            vec![]
        };
        if dirs.is_empty() {
            return Err(invalid(format!("no workspace member matches {selector:?}")));
        }
        Ok(Selection { dirs, wildcard })
    }
}

pub struct Selection {
    pub dirs: Vec<PathBuf>,
    pub wildcard: bool,
}

pub fn label(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn address(name: &str) -> Option<(&str, &str)> {
    let (path, task) = name.split_once(':')?;
    (path.is_empty()
        || path.starts_with("//")
        || path.starts_with("./")
        || path.starts_with("../")
        || path == ".."
        || path == ".")
        .then_some((path, task))
}
