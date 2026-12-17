use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use super::files::Stamp;

pub(super) struct Depfile {
    path: PathBuf,
    before: Option<Stamp>,
}

impl Depfile {
    pub fn new(path: PathBuf) -> Self {
        Self { path, before: None }
    }

    pub fn before_run(&mut self) {
        // Never delete a user-supplied path. Require the action to refresh it.
        self.before = Stamp::read(&self.path).ok();
    }

    pub fn read(self, cwd: &Path) -> io::Result<BTreeSet<PathBuf>> {
        let path = &self.path;
        let read = || {
            if Some(Stamp::read(path)?) == self.before {
                return Err(io::Error::other("not updated by the action"));
            }

            parse(&fs::read_to_string(path)?, cwd)
        };

        read().map_err(|error| io::Error::other(format!("depfile {path:?}: {error}")))
    }
}

fn parse(text: &str, cwd: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let mut rules = 0;
    let text = text.replace("\\\r\n", " ").replace("\\\n", " ");

    for line in text.lines() {
        let mut chars = line.chars().peekable();
        let mut word = String::new();
        let mut target = false;
        let mut prerequisites = false;

        while let Some(c) = chars.next() {
            match c {
                '#' => break,
                '\\' => match chars.peek() {
                    Some(' ' | '\t' | '#' | ':' | '\\') => word.push(chars.next().unwrap()),
                    Some(_) => word.push(c),
                    None => return Err(io::Error::other("unfinished escape")),
                },
                '$' if chars.next_if_eq(&'$').is_some() => word.push('$'),
                ':' if word.len() == 1
                    && word.as_bytes()[0].is_ascii_alphabetic()
                    && matches!(chars.peek(), Some('/' | '\\')) =>
                {
                    word.push(c)
                }
                ':' if !prerequisites && (target || !word.is_empty()) => {
                    prerequisites = true;
                    word.clear();
                }
                ':' | '\0' => return Err(io::Error::other("invalid depfile rule")),
                ' ' | '\t' => {
                    if !word.is_empty() {
                        if prerequisites {
                            paths.insert(cwd.join(&word));
                        } else {
                            target = true;
                        }
                        word.clear();
                    }
                }
                _ => word.push(c),
            }
        }

        if prerequisites {
            rules += 1;
            if !word.is_empty() {
                paths.insert(cwd.join(word));
            }
        } else if target || !word.is_empty() {
            return Err(io::Error::other(format!(
                "expected target: prerequisites in {line:?}"
            )));
        }
    }

    if rules == 0 {
        return Err(io::Error::other("expected a depfile rule"));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compiler_rules() {
        let text = "C:\\build\\a.o other: C:/src/a.c \\\r\n C:\\inc\\a\\ b.h x\\#y # comment\na.h:\nb: x\\#y";
        assert_eq!(
            parse(text, Path::new("")).unwrap(),
            BTreeSet::from(["C:/src/a.c".into(), r"C:\inc\a b.h".into(), "x#y".into()])
        );
    }

    #[test]
    fn rejects_incomplete_rules() {
        for text in ["", "# comment", ": file", "a: b\ninvalid", "a: trailing\\"] {
            assert!(parse(text, Path::new("")).is_err());
        }
    }
}
