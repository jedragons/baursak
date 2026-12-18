//! Label workspace output at the terminal end of a dispatch chain.
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    process::{ExitStatus, Stdio},
};

use anstream::{AutoStream, ColorChoice, stream::RawStream};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::Command,
};

use super::dispatch;
use crate::{
    task::{Task, handle::Inbox},
    watch::process,
};

#[derive(Default)]
pub(super) struct Palette(RefCell<HashMap<String, usize>>);

impl Palette {
    pub fn style(&self, project: &str) -> &'static str {
        // Keep red and yellow available for errors and warnings.
        const STYLES: [&str; 16] = [
            "34", "35", "36", "32", "1;34", "1;35", "1;36", "1;32", "2;34", "2;35", "2;36", "2;32",
            "94", "95", "96", "92",
        ];
        let mut assigned = self.0.borrow_mut();
        if let Some(&index) = assigned.get(project) {
            return STYLES[index];
        }

        // Hash the project alone so build and test share a color. Prefer a
        // new hue for the first four projects, then distinct styles.
        let start = project.chars().map(|c| c as usize).sum::<usize>() % STYLES.len();
        let stride = if assigned.len() < 4 { 4 } else { STYLES.len() };
        let index = (start..start + stride)
            .map(|i| i % STYLES.len())
            .find(|i| !assigned.values().any(|used| used % stride == i % stride))
            .unwrap_or(start);
        assigned.insert(project.to_owned(), index);
        STYLES[index]
    }
}

fn colored(stream: &impl RawStream) -> bool {
    !dispatch::piped() && AutoStream::choice(stream) != ColorChoice::Never
}

fn prefix(id: &str, color: bool) -> String {
    // Only the outermost bk adds terminal styling. Mark forwarded task
    // names so ordinary output like "[//other:task] ..." stays verbatim.
    if dispatch::piped() {
        return format!("\x1e{id}\x1f");
    }
    if color {
        let project = id.split_once(':').map_or(id, |(project, _)| project);
        let code = dispatch::style(project);
        format!("\x1b[{code}m[{id}]\x1b[0m ")
    } else {
        format!("[{id}] ")
    }
}

fn task_prefix(task: &str) -> Option<String> {
    dispatch::local_id(task).map(|id| prefix(&id, colored(&io::stdout())))
}

pub fn echo(task: &Task, command: &str) {
    if !task.quiet {
        let tag = task_prefix(&task.name).unwrap_or_default();
        println!("{tag}$ {command}");
    }
}

pub fn cached(task: &str) {
    if let Some(tag) = task_prefix(task) {
        println!("{tag}[cached]");
    } else {
        println!("[cached] {task}");
    }
}

pub fn task_name(task: &str) -> String {
    if !dispatch::piped()
        && let Some(id) = dispatch::local_id(task)
    {
        return id;
    }
    task.to_owned()
}

pub(super) async fn run(
    mut cmd: Command,
    id: &str,
    input: Option<Inbox>,
    pipe: bool,
) -> io::Result<ExitStatus> {
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    if pipe {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }

    let mut child = process::spawn_command(cmd, true)?;
    if !pipe {
        return child.wait_with_input(input).await;
    }

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (status, (), ()) = tokio::try_join!(
        child.wait_with_input(input),
        forward(stdout, io::stdout(), id),
        forward(stderr, io::stderr(), id),
    )?;
    Ok(status)
}

async fn forward(
    reader: impl AsyncRead + Unpin,
    mut output: impl RawStream,
    id: &str,
) -> io::Result<()> {
    let color = colored(&output);
    let mut tag = None;
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut record = Vec::new();

    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }

        // A nested dispatch or a local command echo already identifies its
        // source. Keep that label instead of stacking the callers' names.
        record.clear();
        if let Some((source, body)) = labeled(&line) {
            record.extend_from_slice(prefix(source, color).as_bytes());
            record.extend_from_slice(body);
        } else {
            let tag = tag.get_or_insert_with(|| prefix(id, color));
            record.extend_from_slice(tag.as_bytes());
            record.extend_from_slice(&line);
        }
        if !record.ends_with(b"\n") {
            record.push(b'\n');
        }
        output.write_all(&record)?;
        output.flush()?;
    }
}

fn labeled(line: &[u8]) -> Option<(&str, &[u8])> {
    let line = line.strip_prefix(b"\x1e")?;
    let end = line.iter().position(|&b| b == 0x1f)?;
    let id = std::str::from_utf8(&line[..end]).ok()?;
    id.starts_with("//").then_some((id, &line[end + 1..]))
}
