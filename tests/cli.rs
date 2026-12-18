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
fn definitions_work_without_a_taskfile_in_the_selected_directory() {
    let dir = TempDir::new("definitions");
    fs::create_dir(dir.path().join("project")).unwrap();

    let output = bk_in(dir.path(), &["-d", "project", "--definitions"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(
        fs::read_to_string(dir.path().join("project/meta/baursak.lua")).unwrap(),
        include_str!("../src/meta.lua")
    );
    assert!(!dir.path().join("meta").exists());
}

#[test]
fn definitions_skip_taskfile_loading_and_execution() {
    let dir = TempDir::new("definitions-skip");
    dir.write("baursak.lua", r#"fs.touch("ran"); error("should not run")"#);
    dir.write("broken.lua", "invalid Lua !!!");

    for args in [
        vec!["--definitions"],
        vec!["-f", "broken.lua", "--definitions"],
    ] {
        let output = bk_in(dir.path(), &args);
        assert!(output.status.success(), "stderr: {}", stderr(&output));
        assert!(!dir.path().join("ran").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("meta/baursak.lua")).unwrap(),
            include_str!("../src/meta.lua")
        );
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

#[test]
fn forward_alias_and_inline_aliases_execution_and_args() {
    let dir = TempDir::new("aliases");
    dir.write(
        "baursak.lua",
        r#"
alias("default", "build")
alias("chain_a", "chain_b")
alias("chain_b", "greet")
alias("pub_to_priv", "_secret")
alias("_priv_alias", "greet")

task("build", {
    quiet = true,
    args = { {name = "target", optional = true} },
    aliases = { "b", "compile" },
    run = function(args)
        print("built:" .. (args.target or "none"))
    end,
})

task("greet", {
    quiet = true,
    args = { {name = "who", default = "world"} },
    aliases = "g",
    run = [[echo "hello:${who}"]],
})

task("noop_aliases", {
    aliases = {},
    run = function()
        print("empty-aliases-ok")
    end,
})

task("_secret", {
    quiet = true,
    run = [[echo "secret-ok"]],
})

task("via_depends", {
    depends = { "default", "b", "g" },
    run = function()
        print("depends-done")
    end,
})

task("via_run", function()
    run("default", { target = "release" })
    run("compile", { target = "debug" })
    run("g", { who = "single" })
    run("chain_a", { who = "lua" })
end)
"#,
    );

    // Default first task is a forward alias to `build`
    let no_args = bk_in(dir.path(), &[]);
    assert!(no_args.status.success(), "stderr: {}", stderr(&no_args));
    assert_eq!(stdout(&no_args).trim(), "built:none");

    // Positional CLI arg forwarded through standalone alias and inline aliases
    let explicit_default = bk_in(dir.path(), &["default", "x86"]);
    assert!(
        explicit_default.status.success(),
        "stderr: {}",
        stderr(&explicit_default)
    );
    assert_eq!(stdout(&explicit_default).trim(), "built:x86");

    let inline_b = bk_in(dir.path(), &["b", "arm64"]);
    assert!(inline_b.status.success(), "stderr: {}", stderr(&inline_b));
    assert_eq!(stdout(&inline_b).trim(), "built:arm64");

    // Single string aliases = "g"
    let single_alias = bk_in(dir.path(), &["g", "baursak"]);
    assert!(
        single_alias.status.success(),
        "stderr: {}",
        stderr(&single_alias)
    );
    assert_eq!(stdout(&single_alias).trim(), "hello:baursak");

    // Empty table aliases = {}
    let empty_aliases = bk_in(dir.path(), &["noop_aliases"]);
    assert!(
        empty_aliases.status.success(),
        "stderr: {}",
        stderr(&empty_aliases)
    );
    assert_eq!(stdout(&empty_aliases).trim(), "empty-aliases-ok");

    // Chained alias
    let chained = bk_in(dir.path(), &["chain_a", "baursak"]);
    assert!(chained.status.success(), "stderr: {}", stderr(&chained));
    assert_eq!(stdout(&chained).trim(), "hello:baursak");

    // Public alias to private task succeeds; private alias rejected from CLI
    let pub_priv = bk_in(dir.path(), &["pub_to_priv"]);
    assert!(pub_priv.status.success(), "stderr: {}", stderr(&pub_priv));
    assert_eq!(stdout(&pub_priv).trim(), "secret-ok");

    let priv_alias = bk_in(dir.path(), &["_priv_alias"]);
    assert!(!priv_alias.status.success());
    assert!(
        stderr(&priv_alias).contains("task `_priv_alias` is private"),
        "stderr: {}",
        stderr(&priv_alias)
    );

    // Dependencies and run()
    let dep = bk_in(dir.path(), &["via_depends"]);
    assert!(dep.status.success(), "stderr: {}", stderr(&dep));
    assert!(stdout(&dep).contains("built:none"));
    assert!(stdout(&dep).contains("hello:world"));
    assert!(stdout(&dep).contains("depends-done"));

    let via_run = bk_in(dir.path(), &["via_run"]);
    assert!(via_run.status.success(), "stderr: {}", stderr(&via_run));
    let run_out = stdout(&via_run);
    assert!(run_out.contains("built:release"));
    assert!(run_out.contains("built:debug"));
    assert!(run_out.contains("hello:single"));
    assert!(run_out.contains("hello:lua"));
}

#[test]
fn list_displays_standalone_and_inline_aliases_aligned() {
    let dir = TempDir::new("aliases-list");
    dir.write(
        "baursak.lua",
        r#"
alias("default", "build")
--- Custom alias description
alias("custom_alias", "build")
alias("_hidden_alias", "build")

--- Build the app
task("build", {
    aliases = { "b", "compile" },
    run = [[echo build]],
})

task("test", {
    aliases = "t",
    run = [[echo test]],
})
"#,
    );

    let out = bk_in(dir.path(), &["--list"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let list_out = stdout(&out);
    assert!(!list_out.contains("_hidden_alias"));

    let expected = "\
Available tasks:
  default             # alias for build
  custom_alias        # Custom alias description
  build (b, compile)  # Build the app
  test (t)
";
    assert_eq!(list_out, expected);
}

#[test]
fn alias_errors_for_missing_target_cycles_and_invalid_fields() {
    let dir = TempDir::new("alias-errors");

    // Missing target
    dir.write("baursak.lua", r#"alias("broken", "missing")"#);
    let missing = bk_in(dir.path(), &["broken"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("alias target `missing` does not exist"),
        "stderr: {}",
        stderr(&missing)
    );

    // Direct self-cycle
    dir.write("baursak.lua", r#"alias("self_loop", "self_loop")"#);
    let self_loop = bk_in(dir.path(), &["self_loop"]);
    assert!(!self_loop.status.success());
    assert!(
        stderr(&self_loop).contains("alias cycle detected: self_loop -> self_loop"),
        "stderr: {}",
        stderr(&self_loop)
    );

    // Mutual cycle
    dir.write(
        "baursak.lua",
        r#"
alias("a", "b")
alias("b", "a")
"#,
    );
    let mutual = bk_in(dir.path(), &["a"]);
    assert!(!mutual.status.success());
    assert!(
        stderr(&mutual).contains("alias cycle detected: a -> b -> a"),
        "stderr: {}",
        stderr(&mutual)
    );

    // Invalid alias / aliases values
    for snippet in [
        r#"alias("", "x")"#,
        r#"alias("x", "")"#,
        r#"task("bad", { aliases = "", run = "echo 1" })"#,
        r#"task("bad", { aliases = { "" }, run = "echo 1" })"#,
        r#"task("bad", { aliases = { foo = "bar" }, run = "echo 1" })"#,
        r#"task("bad", { aliases = 123, run = "echo 1" })"#,
    ] {
        dir.write("baursak.lua", snippet);
        let invalid = bk_in(dir.path(), &["--list"]);
        assert!(
            !invalid.status.success(),
            "expected failure for snippet: {snippet}"
        );
    }
}

#[path = "cli/cache.rs"]
mod cache;
#[path = "cli/dotenv.rs"]
mod dotenv;

#[path = "cli/shared_deps.rs"]
mod shared_deps;

#[path = "cli/args.rs"]
mod args;

#[test]
fn nested_run_reports_one_traceback_with_all_callers() {
    let dir = TempDir::new("traceback");
    dir.write(
        "baursak.lua",
        r#"task("outer", function() run("middle") end)
task("middle", function() run("inner") end)
task("inner", function() run("leaf") end)
task("leaf", function() sh("exit 7") end)
task("build", { depends = { "outer" } })
"#,
    );

    for task in ["outer", "build", "leaf"] {
        let out = bk_in(dir.path(), &[task]);
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(
            err.contains(
                "running task `leaf`: command \"exit 7\" exited with non-zero exit code 7"
            ),
            "{err}"
        );
        assert_eq!(err.matches("stack traceback:").count(), 1, "{err}");
        assert_eq!(err.matches("__mlua_async_poll").count(), 1, "{err}");
        if task != "leaf" {
            assert!(
                err.contains("running task `outer`: running task `middle`: running task `inner`"),
                "{err}"
            );
            let mut frames = err.lines();
            for line in [4, 3, 2, 1] {
                let location = format!("baursak.lua:{line}: in ");
                assert!(frames.any(|frame| frame.contains(&location)), "{err}");
            }
        }
    }
}

#[test]
fn nested_lua_errors_preserve_recursion_and_callback_context() {
    let dir = TempDir::new("traceback-lua");
    dir.write(
        "baursak.lua",
        r#"local function recurse(n)
    if n == 0 then error("boom") end
    recurse(n - 1)
end
task("recursive", function() recurse(3) end)
task("callback", function() is_plat("bogus") end)
local function call(target)
    local ok, err = pcall(run, target)
    if not ok then error(err) end
end
task("check_recursive", function() call("recursive") end)
task("check_callback", function() call("callback") end)
"#,
    );

    for (task, message) in [
        ("recursive", "baursak.lua:2: boom"),
        ("callback", "Unknown platform bogus"),
    ] {
        let out = bk_in(dir.path(), &[&format!("check_{task}")]);
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains(message), "{err}");
        assert_eq!(err.matches("stack traceback:").count(), 1, "{err}");
        assert!(err.contains("baursak.lua:8: in "), "{err}");
        if task == "recursive" {
            assert_eq!(err.matches("baursak.lua:3: in ").count(), 3, "{err}");
        }
    }
}

#[test]
fn run_during_script_loading_keeps_the_main_chunk_frame() {
    let dir = TempDir::new("traceback-load");
    dir.write(
        "baursak.lua",
        "task('bad', function() error('load failed') end)\nrun('bad')\n",
    );
    let out = bk_in(dir.path(), &[]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("baursak.lua:1: load failed"), "{err}");
    assert!(err.contains("baursak.lua:2: in main chunk"), "{err}");
    assert_eq!(err.matches("stack traceback:").count(), 1, "{err}");
}

#[path = "cli/diagnostics.rs"]
mod diagnostics;

#[path = "cli/watch.rs"]
mod watch;

#[path = "cli/sh.rs"]
mod sh;

#[path = "cli/filesystem.rs"]
mod filesystem;

#[path = "cli/registration.rs"]
mod registration;

#[path = "cli/json.rs"]
mod json;

#[path = "cli/handles.rs"]
mod handles;

#[path = "cli/native.rs"]
mod native;

#[path = "cli/doctor.rs"]
mod doctor;

#[path = "cli/workspace.rs"]
mod workspace;

#[test]
fn version_uses_the_package_version_without_loading_a_project() {
    let dir = TempDir::new("version");
    dir.write("baursak.lua", "error('should not load')");
    for flag in ["--version", "-V"] {
        let out = bk_in(dir.path(), &[flag]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(
            stdout(&out).trim(),
            concat!("bk ", env!("CARGO_PKG_VERSION"))
        );
    }
}
