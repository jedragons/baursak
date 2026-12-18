use super::*;

#[test]
fn doctor_reports_each_probe_and_never_installs() {
    let dir = TempDir::new("doctor");
    let source = dir.write(
        "probe.rs",
        r#"
        fn main() {
            assert_eq!(std::env::args().nth(1).as_deref(), Some("--version"));
            let exe = std::env::current_exe().unwrap();
            match exe.file_stem().unwrap().to_str().unwrap() {
                "good" => eprintln!("probe v1.10.0"),
                "old" => println!("probe 1.2.3"),
                "broken" => std::process::exit(2),
                _ => println!("development snapshot"),
            }
        }
    "#,
    );
    let exe = |name: &str| {
        dir.path()
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    };
    assert!(
        Command::new("rustc")
            .current_dir(dir.path())
            .arg(source)
            .arg("-o")
            .arg(exe("good"))
            .status()
            .unwrap()
            .success()
    );
    for name in ["old", "broken", "unknown", "exists"] {
        fs::copy(exe("good"), exe(name)).unwrap();
    }
    dir.write("baursak.lua", r#"
        tool("exists")
        tool("good", { version = ">=1.9.0" })
        tool("old", { version = ">=1.10.0", install = "https://example.org/update" })
        tool("unknown", { version = "=1.2.3" })
        tool("broken", { version = ">=1.0.0" })
        tool("bk-doctor-absent", { install = {
            linux = "echo linux > installed", macos = "echo macos > installed", windows = "echo windows > installed"
        } })
    "#);
    let output = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env("PATH", dir.path())
        .arg("--doctor")
        .output()
        .unwrap();
    let err = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(stdout(&output).contains("✓  exists"), "{err}");
    assert!(
        stdout(&output)
            .lines()
            .any(|line| line.contains("✓  good") && line.contains("1.10.0  (requires >=1.9.0)")),
        "{err}"
    );
    for message in [
        "found 1.2.3  (requires >=1.10.0)",
        "https://example.org/update",
        "could not parse",
        "--version failed",
        "bk-doctor-absent  missing from PATH",
        "2 passed, 4 failed",
    ] {
        assert!(err.contains(message), "{err}");
    }
    for os in ["linux", "macos", "windows"] {
        assert_eq!(
            err.contains(&format!("echo {os}")),
            os == std::env::consts::OS
        );
    }
    assert!(!dir.path().join("installed").exists());
}

#[test]
fn doctor_is_explicit_and_handles_lua_and_shell_errors() {
    let dir = TempDir::new("doctor-custom");
    dir.write(
        "baursak.lua",
        r#"
        task("doctor", function() print("ordinary task") end)
        tool("sdk", {check = function()
            fs.touch("checked")
            return sh("echo ok", {capture = true}).stdout:find("ok") ~= nil
        end})
        tool("target", {check = function() return false end, install = "add target"})
        tool("exception", {check = function() error("probe error") end})
        tool("command", {check = function() sh({"bk-doctor-absent"}) end})
        tool("invalid", {check = function() return 1 end})
    "#,
    );
    for args in [&[][..], &["doctor"], &["--list"]] {
        let out = bk_in(dir.path(), args);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(stdout(&out).contains("doctor") || stdout(&out).contains("ordinary task"));
        assert!(!dir.path().join("checked").exists());
    }
    let out = bk_in(dir.path(), &["--doctor"]);
    let err = stderr(&out);
    assert!(!out.status.success());
    assert!(stdout(&out).contains("✓  sdk"), "{err}");
    assert!(!stdout(&out).contains("ordinary task"));
    for message in [
        "custom check failed",
        "add target",
        "probe error",
        "✗  command",
        "must return a boolean",
        "1 passed, 4 failed",
    ] {
        assert!(err.contains(message), "{err}");
    }
}

#[test]
fn standalone_skips_native_and_can_be_shared_for_filtering() {
    let dir = TempDir::new("doctor-native");
    dir.write("baursak/native/build.lua", "error('unexpected build')");
    dir.write(
        "baursak/doctor.lua",
        r#"
        tool("compiler", {check = function() fs.touch("checked"); return true end})
        tool("unused", {check = function() return false end})
    "#,
    );
    let nested = dir.path().join("nested");
    fs::create_dir(&nested).unwrap();
    for with_taskfile in [false, true] {
        if with_taskfile {
            dir.write("baursak.lua", "require('not_built_yet')");
        }
        let out = bk_in(&nested, &["--doctor"]);
        assert!(
            stderr(&out).contains("1 passed, 1 failed"),
            "{}",
            stderr(&out)
        );
        assert!(dir.path().join("checked").exists());
    }

    dir.write(
        "baursak.lua",
        r#"
        require("doctor")
        task("_compile", {tools = {"compiler"}, run = function() error("ran") end})
        task("build", {aliases = "b", depends = {"_compile"}, args = {"required"}})
        alias("package", "b")
    "#,
    );
    let out = bk_in(&nested, &["--doctor", "package"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("1 tool passed"));
    assert!(!stdout(&out).contains("unused"));
    assert!(stderr(&bk_in(&nested, &["--list"])).contains("unexpected build"));
    let out = bk_in(&nested, &["--doctor", "-f", "../baursak.lua"]);
    assert!(
        stderr(&out).contains("1 passed, 1 failed"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn doctor_validates_declarations_and_arguments() {
    let dir = TempDir::new("doctor-validation");
    for (script, expected) in [
        ("tool(' ')", "tool name"),
        ("tool(1)", "tool name"),
        ("tool('a', true)", "options"),
        ("tool('a', {}, 1)", "expects"),
        ("tool('a', {foo=true})", "unknown tool option"),
        ("tool('a', {version='bad'})", "invalid version"),
        ("tool('a', {install={linux=false}})", "install hint"),
        ("tool('a', {install={win='x'}})", "unknown platform"),
        ("tool('a', {check=1})", "must be a function"),
        (
            "tool('a', {version='1', check=function() end})",
            "cannot be combined",
        ),
        ("tool('a'); tool('a')", "duplicate tool"),
        ("task('t', {tools={true}})", "invalid tools"),
        ("task('t', {tools={'typo'}})", "undeclared tool"),
    ] {
        dir.write("baursak.lua", script);
        let out = bk_in(dir.path(), &["--doctor"]);
        assert!(
            !out.status.success() && stderr(&out).contains(expected),
            "{script}: {}",
            stderr(&out)
        );
    }
    dir.write("baursak.lua", "task('t', {})");
    let empty = bk_in(dir.path(), &["--doctor"]);
    assert!(empty.status.success() && stdout(&empty).contains("No tools declared."));
    for arg in [
        "--list",
        "--definitions",
        "--dump",
        "--watch",
        "--explain",
        "--timings",
        "--rerun",
        "extra",
    ] {
        let out = bk_in(dir.path(), &["--doctor", "t", arg]);
        assert_eq!(out.status.code(), Some(2), "{arg}: {}", stderr(&out));
    }
}

#[test]
fn doctor_aligns_names_and_keeps_captured_output_plain() {
    let dir = TempDir::new("doctor-output");
    dir.write(
        "baursak.lua",
        r#"
        tool("短", {check = function() return true end})
        tool("test", {check = function() return true end})
    "#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env_remove("CLICOLOR_FORCE")
        .arg("--doctor")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        [
            "  ✓  短    custom check passed",
            "  ✓  test  custom check passed",
            "",
            "  All 2 tools passed",
        ]
    );
}
