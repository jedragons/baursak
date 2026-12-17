use super::*;

fn invoke(dir: &TempDir, script: &str) -> Output {
    dir.write("baursak.lua", script);
    let output = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env("BK_SH_BIN", env!("CARGO_BIN_EXE_bk"))
        .env("BK_SH_PARENT", "parent")
        .arg("test")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        stdout(&output),
        stderr(&output)
    );
    output
}

#[test]
fn shell_results_and_failures() {
    let dir = TempDir::new("sh-result");
    let output = invoke(
        &dir,
        r#"
task("test", { quiet = true, run = function()
    local ok = sh("echo visible")
    assert(ok.ok and ok.code == 0 and not ok.error and not ok.timed_out)
    assert(ok.stdout == nil and ok.stderr == nil)

    local failure = sh("echo out; echo err >&2; exit 7", { capture = true, check = false })
    assert(not failure.ok and failure.code == 7 and failure.error and not failure.timed_out)
    assert(failure.stdout:match("^out\r?\n$") and failure.stderr:match("^err\r?\n$"))
    assert(not pcall(sh, "exit 7"))

    local missing = sh({ "bk-does-not-exist-62830" }, { check = false })
    assert(not missing.ok and missing.code == nil and missing.error and not missing.timed_out)
    assert(not pcall(sh, { "bk-does-not-exist-62830" }))
    local file = sh("echo unexpected", { stdin = { file = "missing" }, check = false })
    assert(not file.ok and file.error and file.code == nil)
end })
"#,
    );
    assert_eq!(stdout(&output).trim(), "visible");
    assert!(output.stderr.is_empty());
}

#[test]
fn command_overrides_are_local_and_relative_to_the_task() {
    let dir = TempDir::new("sh-cwd");
    dir.write(".env", "BK_SH_DOT=from-file");
    dir.write(
        "work/sub/check.lua",
        r#"
task("check", { dotenv = false, run = function()
    local f = assert(io.open("result", "a"))
    f:write(os.getenv("BK_SH_PARENT") or "-", "/", os.getenv("BK_SH_DOT") or "-", "\n")
    f:close()
end })
"#,
    );
    let out = invoke(
        &dir,
        r#"
task("test", { working_dir = "work", run = function()
    local cmd = { os.getenv("BK_SH_BIN"), "-f", "check.lua", "check" }
    local opts = { cwd = "sub", env = { BK_SH_PARENT = false, BK_SH_DOT = "override" } }
    sh(cmd, opts)
    sh(cmd, { cwd = "sub", inherit_env = false, env = { BK_SH_PARENT = "only" } })
    sh(cmd, { cwd = "sub" })
    assert(opts.env.BK_SH_DOT == "override" and os.getenv("BK_SH_DOT") == "from-file")
    assert(os.getenv("BK_SH_PARENT") == "parent")
    assert(io.open("sub/result", "r")):close()
end })
"#,
    );
    assert!(!stdout(&out).contains("override"));
    let contents = fs::read_to_string(dir.path().join("work/sub/result")).unwrap();
    assert_eq!(
        contents.replace("\r\n", "\n"),
        "-/override\nonly/-\nparent/from-file\n"
    );
}

#[test]
fn file_redirection_and_combined_streams() {
    let dir = TempDir::new("sh-files");
    dir.write("sub/input", "start\n");
    dir.write("sub/log", "obsolete content");
    let out = invoke(
        &dir,
        r#"
task("test", { quiet = true, run = function()
    sh("PATH=/usr/bin:$PATH; cat", { cwd = "sub", stdin = { file = "input" }, stdout = { file = "log" } })
    local cmd = "printf a; printf b >&2; printf c"
    sh(cmd, { cwd = "sub", stdout = { file = "log", append = true }, stderr = "stdout" })
    local result = sh(cmd, { stdout = "capture", stderr = "stdout" })
    assert(result.stdout == "abc" and result.stderr == nil)
    result = sh(cmd, { stdout = "null", stderr = "capture" })
    assert(result.stdout == nil and result.stderr == "b")
    sh(cmd, { stdout = "null", stderr = "stdout" })
    sh("PATH=/usr/bin:$PATH; cat", { stdin = "null" })
    sh("printf visible >&2", { stderr = "stdout" })
end })
"#,
    );
    assert_eq!(stdout(&out), "visible");
    assert!(out.stderr.is_empty());
    assert_eq!(fs::read(dir.path().join("sub/log")).unwrap(), b"start\nabc");
}

#[test]
fn drains_both_pipes_while_sending_binary_input() {
    let dir = TempDir::new("sh-binary");
    dir.write("large", &"x".repeat(524288));
    invoke(
        &dir,
        r#"
task("test", function()
    local bytes = string.rep("a\0\255z", 131072)
    local result = sh("PATH=/usr/bin:$PATH; cat large; cat large >&2; cat", {
        input = bytes,
        capture = true,
        timeout = 15,
    })
    assert(result.stdout == string.rep("x", 524288) .. bytes)
    assert(result.stderr == string.rep("x", 524288))
    assert(sh("PATH=/usr/bin:$PATH; cat", { input = "", capture = true }).stdout == "")
end)
"#,
    );
}

#[test]
fn invalid_options_never_launch_a_command() {
    let dir = TempDir::new("sh-options");
    invoke(
        &dir,
        r#"
task("test", function()
    for _, opts in ipairs({
        { unknown = true },
        { capture = true, stdout = "inherit" },
        { capture = true, stderr = "null" },
        { input = "", stdin = "null" },
        { stdin = "capture" },
        { stdin = { file = "input", append = true } },
        { stdout = "stdout" },
        { stderr = { file = "log", typo = true } },
        { timeout = 0 }, { timeout = -2 }, { timeout = math.huge },
        { env = { KEY = true } }, { env = { ["bad=name"] = "value" } },
        { env = { "invalid" } }, { cwd = false }, { input = 123 },
        { inherit_env = 1 }, { capture = "false" },
    }) do
        opts.check = false
        assert(not pcall(sh, "echo ran > marker", opts))
    end
    assert(not pcall(sh, { "echo", capture = true }))
    assert(not pcall(sh, { "echo", [3] = "gap" }))
    assert(not pcall(sh, {}, { check = false }))
    assert(not pcall(sh, { "echo", "a\0b" }, { check = false }))
end)
"#,
    );
    assert!(!dir.path().join("marker").exists());
    assert!(!dir.path().join("log").exists());
}

#[test]
fn timeout_stops_descendants_and_keeps_partial_output() {
    let dir = TempDir::new("sh-timeout");
    invoke(
        &dir,
        r#"
task("test", function()
    local result = sh("PATH=/usr/bin:$PATH; printf ready; (sleep 2; echo late > marker) & wait", {
        timeout = 0.75,
        check = false,
        capture = true,
    })
    assert(not result.ok and result.timed_out and result.error and result.code == nil)
    assert(result.stdout == "ready")
    local ok, err = pcall(sh, "PATH=/usr/bin:$PATH; sleep 10", { timeout = 0.1 })
    assert(not ok and tostring(err):find("timed out"))
end)
"#,
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!dir.path().join("marker").exists());
}

#[test]
fn popen_reads_lua_formats_and_validates_writes_before_sending_bytes() {
    let dir = TempDir::new("popen");
    invoke(
        &dir,
        r#"
task("test", function()
    local input = assert(io.popen([[printf ' -2.5e1 0x10tail\nline\nabc']]))
    local decimal, hex, rest = input:read("n", "*n", "l")
    assert(decimal == -25 and hex == 16 and rest == "tail")
    assert(input:read("L") == "line\n")
    assert(input:read(0) == "" and input:read(2) == "ab")
    assert(input:read("a") == "c" and input:read() == nil)
    assert(input:close())

    local output = assert(io.popen("PATH=/usr/bin:$PATH; cat > result", "w"))
    assert(not pcall(output.write, output, "unexpected", false))
    assert(output:write("answer=", 42) == output)
    assert(io.close(output))
    assert(fs.read("result") == "answer=42")
end)
"#,
    );
}
