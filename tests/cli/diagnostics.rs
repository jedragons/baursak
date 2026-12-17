use super::*;

#[test]
fn cache_decisions_preserve_stdout_and_are_opt_in() {
    let dir = TempDir::new("explain");
    dir.write("src", "hello");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    cache = { inputs = { "src" }, outputs = { "out" }, hash = "content" },
    run = function()
        fs.write("out", fs.read("src"))
        print("built")
    end,
})
"#,
    );

    let check = |args: &[&str], expected: &str, reason: &str| {
        let out = bk_in(dir.path(), args);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(stdout(&out).trim(), expected);
        assert_eq!(stderr(&out).trim(), reason);
    };

    let explain = &["--explain", "build"];
    check(explain, "built", "[cache] build: miss (no previous entry)");
    check(&["build"], "[cached] build", "");
    check(explain, "[cached] build", "[cache] build: hit");

    let timed = bk_in(dir.path(), &["--timings", "build"]);
    assert!(timed.status.success(), "{}", stderr(&timed));
    assert!(stderr(&timed).trim().ends_with("ms (cached)"));

    check(
        &["--explain", "-r"],
        "built",
        "[cache] build: miss (--rerun)",
    );

    dir.write("src", "world");
    check(explain, "built", "[cache] build: miss (inputs changed)");
    dir.write("out", "other");
    check(explain, "built", "[cache] build: miss (outputs changed)");
    fs::remove_file(dir.path().join("out")).unwrap();
    check(explain, "built", "[cache] build: miss (missing output)");
}

#[test]
fn explains_dependencies_and_skipped_writes_without_argument_or_environment_values() {
    let dir = TempDir::new("explain-dependency");
    dir.write(
        "baursak.lua",
        r#"
task("dep", {
    cache = { env = { "BK_PRIVATE" } },
    run = function() end,
})
task("build", {
    depends = { "dep" },
    args = { "key" },
    cache = { inputs = { "baursak.lua" } },
    run = function() end,
})
task("missing", {
    cache = { inputs = { "baursak.lua" }, outputs = { "never" } },
    run = function() end,
})
"#,
    );

    let build = |value| {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .args(["--explain", "--timings", "build", "private-arg"])
            .env("BK_PRIVATE", value)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(!stderr(&out).contains("private-"));
        stderr(&out)
    };
    build("private-one");
    let log = build("private-two");
    assert!(
        log.contains("[cache] dep: miss (task, arguments or environment changed)"),
        "{log}"
    );
    assert!(
        log.contains("[cache] build: miss (dependency or module changed)"),
        "{log}"
    );
    assert!(
        log.contains("[timing] dep:") && log.contains("[timing] build:"),
        "{log}"
    );

    let out = bk_in(dir.path(), &["--explain", "missing"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("[cache] missing: not saved (missing output)"));
}

#[test]
fn timings_include_nested_lua_calls_and_failures() {
    let dir = TempDir::new("timings");
    dir.write(
        "baursak.lua",
        r#"
task("child", function() print("ran") end)
task("top", function()
    run("child")
    error("broken")
end)
"#,
    );
    let out = bk_in(dir.path(), &["--timings", "top"]);
    assert!(!out.status.success());
    assert_eq!(stdout(&out).trim(), "ran");

    let log = stderr(&out);
    assert!(!log.contains("[cache]"));
    assert!(log.contains("broken"));
    let mut timings = log.lines().filter(|line| line.starts_with("[timing]"));
    for (name, status) in [("child", "ok"), ("top", "failed")] {
        let duration = timings
            .next()
            .unwrap()
            .strip_prefix(&format!("[timing] {name}: "))
            .unwrap()
            .strip_suffix(&format!(" ms ({status})"))
            .unwrap();
        assert!(duration.parse::<f64>().unwrap() >= 0.0);
    }
    assert!(timings.next().is_none());
}
