use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("baursak-test-{name}-{pid}-{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&target, contents).expect("write test file");
        target
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn bk(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bk"))
        .args(args)
        .output()
        .expect("run bk binary")
}

fn bk_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run bk binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn has_ancestor_taskfile(mut dir: &Path) -> bool {
    const NAMES: &[&str] = &[
        "baursak.lua",
        ".baursak.lua",
        "baursak/tasks.lua",
        ".baursak/tasks.lua",
    ];
    loop {
        if NAMES.iter().any(|name| dir.join(name).exists()) {
            return true;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return false,
        }
    }
}

#[test]
fn dump_prints_discovered_and_specified_files_without_executing_lua() {
    let dir = TempDir::new("dump");
    let content = "-- marker\nerror(\"should not run\")\ntask(\"hello\", \"echo hi\")\n";
    dir.write("baursak.lua", content);
    let nested = dir.path().join("sub/deep");
    fs::create_dir_all(&nested).unwrap();

    let custom_content = "-- custom file\nerror(\"also should not run\")\n";
    let custom_path = dir.write("custom.lua", custom_content);

    let out_dir = bk(&["-d", dir.path().to_str().unwrap(), "--dump"]);
    assert!(out_dir.status.success(), "stderr: {}", stderr(&out_dir));
    assert_eq!(stdout(&out_dir), content);

    let out_nested = bk_in(&nested, &["--dump"]);
    assert!(
        out_nested.status.success(),
        "stderr: {}",
        stderr(&out_nested)
    );
    assert_eq!(stdout(&out_nested), content);

    let out_file = bk(&["-f", custom_path.to_str().unwrap(), "--dump"]);
    assert!(out_file.status.success(), "stderr: {}", stderr(&out_file));
    assert_eq!(stdout(&out_file), custom_content);
}

#[test]
fn dump_errors_when_file_missing() {
    let dir = TempDir::new("dump-missing");
    let missing = dir.path().join("does-not-exist.lua");

    let out_file = bk(&["-f", missing.to_str().unwrap(), "--dump"]);
    assert!(!out_file.status.success());

    if !has_ancestor_taskfile(dir.path()) {
        let out_dir = bk_in(dir.path(), &["--dump"]);
        assert!(!out_dir.status.success());
        assert!(
            stderr(&out_dir).contains("no task file found"),
            "stderr: {}",
            stderr(&out_dir)
        );
    }
}

#[test]
fn quiet_tasks_suppress_command_echo_and_respect_run_boundaries() {
    let dir = TempDir::new("quiet");
    dir.write(
        "baursak.lua",
        r#"
task("loud_shell", [[echo "loud-shell-out"]])

task("quiet_shell", {
    quiet = true,
    run = [[echo "quiet-shell-out"]],
})

task("quiet_fn", {
    quiet = true,
    run = function()
        sh([[echo "fn-str-out"]])
        sh({ "echo", "fn-tbl-out" })
    end,
})

task("loud_callee", [[echo "callee-loud"]])

task("quiet_callee", {
    quiet = true,
    run = function()
        sh([[echo "callee-quiet"]])
    end,
})

task("quiet_calls_loud", {
    quiet = true,
    run = function()
        sh([[echo "outer-quiet"]])
        run("loud_callee")
    end,
})

task("loud_calls_quiet", function()
    sh([[echo "outer-loud"]])
    run("quiet_callee")
end)
"#,
    );

    let loud = bk_in(dir.path(), &["loud_shell"]);
    assert!(loud.status.success(), "stderr: {}", stderr(&loud));
    assert!(stdout(&loud).contains("$ echo \"loud-shell-out\""));
    assert!(stdout(&loud).contains("loud-shell-out"));

    let quiet = bk_in(dir.path(), &["quiet_shell"]);
    assert!(quiet.status.success(), "stderr: {}", stderr(&quiet));
    assert!(!stdout(&quiet).contains("$ "));
    assert_eq!(stdout(&quiet).trim(), "quiet-shell-out");

    let quiet_fn = bk_in(dir.path(), &["quiet_fn"]);
    assert!(quiet_fn.status.success(), "stderr: {}", stderr(&quiet_fn));
    assert!(!stdout(&quiet_fn).contains("$ "));
    assert!(stdout(&quiet_fn).contains("fn-str-out"));
    assert!(stdout(&quiet_fn).contains("fn-tbl-out"));

    let q_to_l = bk_in(dir.path(), &["quiet_calls_loud"]);
    assert!(q_to_l.status.success(), "stderr: {}", stderr(&q_to_l));
    let q_to_l_out = stdout(&q_to_l);
    assert!(!q_to_l_out.contains("$ echo \"outer-quiet\""));
    assert!(q_to_l_out.contains("outer-quiet"));
    assert!(q_to_l_out.contains("$ echo \"callee-loud\""));
    assert!(q_to_l_out.contains("callee-loud"));

    let l_to_q = bk_in(dir.path(), &["loud_calls_quiet"]);
    assert!(l_to_q.status.success(), "stderr: {}", stderr(&l_to_q));
    let l_to_q_out = stdout(&l_to_q);
    assert!(l_to_q_out.contains("$ echo \"outer-loud\""));
    assert!(l_to_q_out.contains("outer-loud"));
    assert!(!l_to_q_out.contains("$ echo \"callee-quiet\""));
    assert!(l_to_q_out.contains("callee-quiet"));
}
