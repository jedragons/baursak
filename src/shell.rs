use std::{
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use crate::dotenv::EnvironmentAdditions;
use tokio::process::Command;

enum ShellKind {
    Posix,
    PowerShell,
    Cmd,
}

struct Shell {
    kind: ShellKind,
    path: PathBuf,
}

pub async fn run_cmd(cmd: &str, cwd: &Path, env: &EnvironmentAdditions) -> Result<i32, io::Error> {
    do_run(shell_command(cmd, env), cwd).await
}

fn detected_shell() -> &'static Shell {
    static SHELL: OnceLock<Shell> = OnceLock::new();
    SHELL.get_or_init(|| find_shell().expect("BUG: No shell available"))
}

pub fn shell_path() -> &'static Path {
    &detected_shell().path
}

/// Builds a command that runs `cmd` in the detected shell.
pub fn shell_command(cmd: &str, env: &EnvironmentAdditions) -> Command {
    let shell = detected_shell();

    let mut command = Command::new(&shell.path);
    command.envs(env.additions());
    match shell.kind {
        ShellKind::Posix => {
            command.arg("-c").arg(cmd);
        }
        ShellKind::PowerShell => {
            command.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                cmd,
            ]);
        }
        ShellKind::Cmd => {
            command.args(["/d", "/s", "/c"]);
            #[cfg(windows)]
            command.raw_arg(format!("\"{cmd}\""));
            #[cfg(not(windows))]
            command.arg(cmd);
        }
    }

    command
}

pub async fn run_program(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &EnvironmentAdditions,
) -> Result<i32, io::Error> {
    let mut command = Command::new(program);
    command.args(args).envs(env.additions());
    do_run(command, cwd).await
}

async fn do_run(mut command: Command, cwd: &Path) -> Result<i32, io::Error> {
    command.current_dir(cwd);
    let result = crate::watch::process::spawn(command)?.wait().await?;

    #[cfg(unix)]
    if let Some(signal) = result.signal() {
        return Err(io::Error::other(format!(
            "Process terminated by signal {signal}"
        )));
    }

    Ok(result.code().unwrap_or(0))
}

fn find_shell() -> Option<Shell> {
    let from_env = ["SHELL", "BAURSAK_SHELL"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|value| !value.is_empty())
        .find_map(|value| resolve_shell(Path::new(&value)));
    if from_env.is_some() {
        return from_env;
    }

    #[cfg(unix)]
    return find_unix_shell();

    #[cfg(windows)]
    return find_windows_shell();

    #[cfg(not(any(unix, windows)))]
    None
}

#[cfg(unix)]
fn find_unix_shell() -> Option<Shell> {
    const NAMES: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ash", "pwsh"];
    const CONVENTIONAL: &[&str] = &[
        "/bin/sh",
        "/usr/bin/sh",
        "/bin/bash",
        "/usr/bin/bash",
        "/usr/local/bin/bash",
        "/opt/homebrew/bin/bash",
        "/bin/zsh",
        "/usr/bin/zsh",
        "/usr/local/bin/zsh",
        "/opt/homebrew/bin/zsh",
        "/bin/dash",
        "/bin/ksh",
        "/run/current-system/sw/bin/sh",
        "/run/current-system/sw/bin/bash",
        "/system/bin/sh",
        "/data/data/com.termux/files/usr/bin/sh",
    ];

    let shell = NAMES
        .iter()
        .chain(CONVENTIONAL)
        .find_map(|name| resolve_shell(Path::new(name)))
        .or_else(|| {
            std::fs::read_to_string("/etc/shells")
                .ok()?
                .lines()
                .find_map(|line| {
                    let line = line.trim();
                    (!line.is_empty() && !line.starts_with('#'))
                        .then(|| resolve_shell(Path::new(line)))?
                })
        });
    #[cfg(target_os = "macos")]
    let shell = shell.or_else(macos_user_shell);
    shell
}

#[cfg(windows)]
fn find_windows_shell() -> Option<Shell> {
    const POSIX_NAMES: &[&str] = &["sh", "bash", "zsh"];
    const POSIX_RELATIVE: &[&str] = &[
        r"bin\bash.exe",
        r"usr\bin\bash.exe",
        r"bin\sh.exe",
        r"usr\bin\sh.exe",
        r"bin\zsh.exe",
        r"usr\bin\zsh.exe",
    ];

    let posix_in = |root: &Path| {
        POSIX_RELATIVE
            .iter()
            .find_map(|rel| resolve_shell(&root.join(rel)))
    };

    if let Some(shell) = POSIX_NAMES.iter().find_map(|name| {
        which::which_all(name)
            .ok()?
            .filter(|path| !is_wsl_launcher(path))
            .find_map(|path| resolve_shell(&path))
    }) {
        return Some(shell);
    }

    if let Some(shell) = which::which_all("git").ok().and_then(|mut paths| {
        paths.find_map(|git| git.ancestors().skip(1).take(3).find_map(posix_in))
    }) {
        return Some(shell);
    }

    let env_path = |var: &str| {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };

    let mut roots: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env_path)
        .map(|dir| dir.join("Git"))
        .collect();
    if let Some(dir) = env_path("LOCALAPPDATA") {
        roots.push(dir.join(r"Programs\Git"));
    }
    if let Some(dir) = env_path("USERPROFILE") {
        roots.push(dir.join(r"scoop\apps\git\current"));
        roots.push(dir.join(r"scoop\apps\msys2\current"));
    }
    if let Some(dir) = env_path("MSYS2_ROOT") {
        roots.push(dir);
    }
    roots.extend(
        [
            r"C:\Program Files\Git",
            r"C:\Program Files (x86)\Git",
            r"C:\msys64",
            r"C:\msys32",
            r"C:\tools\msys64",
            r"C:\cygwin64",
            r"C:\cygwin",
            r"C:\tools\cygwin",
        ]
        .map(PathBuf::from),
    );

    if let Some(shell) = roots.iter().find_map(|root| posix_in(root)) {
        return Some(shell);
    }

    if let Some(shell) = ["pwsh", "powershell"]
        .iter()
        .find_map(|name| resolve_shell(Path::new(name)))
    {
        return Some(shell);
    }

    let mut fallbacks = Vec::new();
    if let Some(dir) = env_path("ProgramFiles") {
        fallbacks.push(dir.join(r"PowerShell\7\pwsh.exe"));
    }
    if let Some(root) = env_path("SystemRoot") {
        fallbacks.push(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    }
    fallbacks.extend(
        [
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            "cmd",
        ]
        .map(PathBuf::from),
    );
    if let Some(comspec) = env_path("COMSPEC") {
        fallbacks.push(comspec);
    }
    if let Some(root) = env_path("SystemRoot") {
        fallbacks.push(root.join(r"System32\cmd.exe"));
    }
    fallbacks.push(PathBuf::from(r"C:\Windows\System32\cmd.exe"));

    fallbacks.iter().find_map(|path| resolve_shell(path))
}

#[cfg(windows)]
fn is_wsl_launcher(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(
            c.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .as_str(),
            "system32" | "syswow64" | "sysnative" | "windowsapps"
        )
    })
}

#[cfg(target_os = "macos")]
fn macos_user_shell() -> Option<Shell> {
    let user = std::env::var("USER")
        .ok()
        .filter(|user| !user.is_empty())
        .or_else(|| {
            let output = std::process::Command::new("/usr/bin/id")
                .arg("-un")
                .output()
                .ok()?;
            let name = String::from_utf8(output.stdout).ok()?.trim().to_owned();
            (!name.is_empty()).then_some(name)
        })?;

    let output = std::process::Command::new("/usr/bin/dscl")
        .args([".", "-read", &format!("/Users/{user}"), "UserShell"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    String::from_utf8(output.stdout)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("UserShell:"))
        .map(str::trim)
        .and_then(|path| resolve_shell(Path::new(path)))
}

fn resolve_shell(name: &Path) -> Option<Shell> {
    let path = which::which(name).ok()?;
    let kind = shell_kind(&path)?;
    Some(Shell { kind, path })
}

fn shell_kind(path: &Path) -> Option<ShellKind> {
    match path.file_stem()?.to_str()?.to_ascii_lowercase().as_str() {
        "sh" | "dash" | "ash" | "ksh" | "mksh" | "bash" | "zsh" => Some(ShellKind::Posix),
        "pwsh" | "powershell" => Some(ShellKind::PowerShell),
        "cmd" => Some(ShellKind::Cmd),
        _ => None,
    }
}
