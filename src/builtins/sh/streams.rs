use std::{fs::File, io, path::Path, process::Stdio};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
};

use super::options::{Options, Redirect, Stream};

#[derive(Default)]
pub(super) struct Pipes {
    pub merged: Option<ChildStdout>,
    pub stdout_file: Option<File>,
    pub stderr_file: Option<File>,
}

// Git Bash cannot write to inherited append-only handles on Windows. Give
// the child a pipe and stream into the append handle from the parent. This
// keeps concurrent appenders safe without buffering the whole log in memory.
fn output_mode<'a>(
    cwd: &Path,
    mode: &'a Stream,
    sink: &mut Option<File>,
) -> io::Result<&'a Stream> {
    if cfg!(windows)
        && let Stream::File(path) = mode
        && path.append
    {
        *sink = Some(open_output(cwd, path)?);
        return Ok(&Stream::Capture);
    }
    Ok(mode)
}

pub(super) fn configure(command: &mut Command, cwd: &Path, opts: &Options) -> io::Result<Pipes> {
    command.stdin(match &opts.stdin {
        Stream::Pipe => Stdio::piped(),
        _ if opts.input.is_some() => Stdio::piped(),
        Stream::Inherit => Stdio::inherit(),
        Stream::Null => Stdio::null(),
        Stream::File(path) => File::open(cwd.join(&path.file))?.into(),
        _ => unreachable!("invalid stdin mode"),
    });

    let mut pipes = Pipes::default();
    let stdout = output_mode(cwd, &opts.stdout, &mut pipes.stdout_file)?;
    let stderr = output_mode(cwd, &opts.stderr, &mut pipes.stderr_file)?;

    if !matches!(stderr, Stream::Stdout) {
        command.stdout(output(cwd, stdout)?);
        command.stderr(output(cwd, stderr)?);
        return Ok(pipes);
    }

    // Duplicate the same destination before spawning. In particular, two
    // independent pipes would lose the order of writes to stdout and stderr.
    match stdout {
        Stream::Capture => {
            let (reader, writer) = io::pipe()?;
            command.stdout(writer.try_clone()?).stderr(writer);
            #[cfg(unix)]
            let handle = std::os::fd::OwnedFd::from(reader);
            #[cfg(windows)]
            let handle = std::os::windows::io::OwnedHandle::from(reader);
            pipes.merged = Some(ChildStdout::from_std(handle.into())?);
        }
        Stream::File(path) => {
            let file = open_output(cwd, path)?;
            command.stdout(file.try_clone()?).stderr(file);
        }
        Stream::Null => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        Stream::Inherit => {
            command.stderr(io::stdout());
        }
        Stream::Pipe | Stream::Stdout => unreachable!("stdout cannot redirect to itself"),
    }
    Ok(pipes)
}

fn output(cwd: &Path, stream: &Stream) -> io::Result<Stdio> {
    match stream {
        Stream::Inherit => Ok(Stdio::inherit()),
        Stream::Null => Ok(Stdio::null()),
        Stream::Capture => Ok(Stdio::piped()),
        Stream::File(path) => Ok(open_output(cwd, path)?.into()),
        Stream::Pipe | Stream::Stdout => unreachable!("merged output handled separately"),
    }
}

fn open_output(cwd: &Path, redirect: &Redirect) -> io::Result<File> {
    File::options()
        .write(true)
        .create(true)
        .append(redirect.append)
        .truncate(!redirect.append)
        .open(cwd.join(&redirect.file))
}

pub(super) async fn write(stdin: Option<ChildStdin>, input: Option<&[u8]>) -> io::Result<()> {
    if let (Some(mut pipe), Some(bytes)) = (stdin, input)
        && let Err(error) = pipe.write_all(bytes).await
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error);
    }
    Ok(())
}

pub(super) async fn read(
    pipe: Option<impl AsyncRead + Unpin>,
    file: Option<File>,
    buf: &mut Option<Vec<u8>>,
) -> io::Result<()> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };

    if let Some(file) = file {
        let mut file = tokio::fs::File::from_std(file);
        tokio::io::copy(&mut pipe, &mut file).await?;
        file.flush().await?;
    } else {
        pipe.read_to_end(buf.insert(Vec::new())).await?;
    }
    Ok(())
}
