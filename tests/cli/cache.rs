use super::*;

fn invoke(dir: &TempDir, args: &[&str], value: Option<&str>) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bk"));
    cmd.current_dir(dir.path())
        .args(args)
        .env_remove("BK_TEST_VALUE");
    if let Some(value) = value {
        cmd.env("BK_TEST_VALUE", value);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    stdout(&out)
}

fn cached(dir: &TempDir, args: &[&str]) -> bool {
    invoke(dir, args, None).contains("[cached]")
}

#[test]
fn glob_sets_aliases_and_output_verification() {
    let dir = TempDir::new("cache-globs");
    let script = r#"
alias("make", "build")
task("build", {
    aliases = {"b"},
    working_dir = "app",
    cache = {
        inputs = {"src/**", "./src/*.rs", "!src/generated/**"},
        outputs = {"dist/**"},
    },
    run = "echo done > dist/out",
})
"#;
    dir.write("baursak.lua", script);
    let input = dir.write("app/src/a.rs", "one");
    let out = dir.write("app/dist/out", "stale");

    assert!(!cached(&dir, &["make"]));
    assert_eq!(invoke(&dir, &["b"], None).trim(), "[cached] build");

    dir.write("app/src/generated/a", "ignored");
    assert!(cached(&dir, &["build"]));

    // Touching the input should refresh its metadata without running the task.
    fs::File::options()
        .write(true)
        .open(&input)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_234_567_890))
        .unwrap();
    assert!(cached(&dir, &["build"]));
    assert!(cached(&dir, &["build"]));

    fs::write(&input, "two").unwrap();
    assert!(!cached(&dir, &["build"]));

    let extra = dir.write("app/src/sub/z", "more");
    assert!(!cached(&dir, &["build"]));
    fs::remove_file(extra).unwrap();
    assert!(!cached(&dir, &["build"]));

    // Keep the output size unchanged.
    let mut bytes = fs::read(&out).unwrap();
    bytes[0] = b'X';
    fs::write(&out, bytes).unwrap();
    assert!(!cached(&dir, &["build"]));

    fs::remove_file(&out).unwrap();
    assert!(!cached(&dir, &["build"]));

    dir.write("app/dist/extra", "added");
    assert!(!cached(&dir, &["build"]));
    assert!(cached(&dir, &["make"]));

    dir.write("baursak.lua", &format!("{script}\n-- changed"));
    assert!(!cached(&dir, &["build"]));
}

#[test]
fn lint_args_and_exact_env_are_hashed_and_corruption_is_a_miss() {
    let dir = TempDir::new("cache-env");
    dir.write(
        "baursak.lua",
        r#"
task("lint", {
    args = {"target"},
    cache = {
        env = {"BK_TEST_VALUE"},
    },
    run = "echo lint",
})
"#,
    );

    let args = ["lint", "private-argument"];
    assert!(!cached(&dir, &args));
    assert!(cached(&dir, &args));
    assert!(!cached(&dir, &["lint", "private-argument", "extra"]));
    assert!(!cached(&dir, &["lint", "other"]));

    let empty = invoke(&dir, &["lint", "other"], Some(""));
    assert!(!empty.contains("[cached]"));
    let lint = || invoke(&dir, &args, Some("private-value"));
    assert!(!lint().contains("[cached]"));
    assert!(lint().contains("[cached]"));

    let metadata = fs::read_dir(dir.path().join(".baursak/cache/v1"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().unwrap() == "json")
        .unwrap();
    let text = fs::read_to_string(&metadata).unwrap();
    assert!(!text.contains("private-value"));
    assert!(!text.contains("private-argument"));

    fs::write(metadata, "{broken").unwrap();
    assert!(!lint().contains("[cached]"));
}

#[test]
fn force_runs_refresh_dependency_graph_and_preserve_outputs() {
    let dir = TempDir::new("cache-rerun");
    dir.write(
        "baursak.lua",
        r#"
task("dep", {
    cache = {
        env = {"BK_TEST_VALUE"},
        outputs = {"log"},
    },
    run = "echo dep >> log",
})

task("top", {
    depends = {"dep"},
    cache = {
        env = {"BK_TEST_VALUE"},
    },
    run = "echo top",
})

task("wrapper", function()
    run("top")
end)
"#,
    );
    assert!(!cached(&dir, &["wrapper"]));
    for flag in ["-r", "--rerun"] {
        let output = invoke(&dir, &["wrapper"], None);
        assert_eq!(
            output.lines().collect::<Vec<_>>(),
            ["[cached] dep", "[cached] top"]
        );
        assert!(!cached(&dir, &[flag, "wrapper"]));
    }
    assert!(cached(&dir, &["wrapper"]));

    let log = fs::read_to_string(dir.path().join("log")).unwrap();
    assert_eq!(log.lines().count(), 3);
}

#[test]
fn unstable_and_missing_results_are_never_saved() {
    let dir = TempDir::new("cache-unstable");
    dir.write(
        "baursak.lua",
        r#"
task("mutate", {
    cache = {
        inputs = {"src"},
    },
    run = "echo more >> src",
})

task("missing", {
    cache = {
        inputs = {"src"},
        outputs = {"one", "two/**"},
    },
    run = "echo ok > one",
})

task("all", {
    cache = {
        inputs = {"**"},
        hash = "content",
    },
    run = "echo lint",
})
"#,
    );
    dir.write("src", "initial");
    for task in ["mutate", "missing"] {
        assert!(!cached(&dir, &[task]));
        assert!(!cached(&dir, &[task]));
    }

    assert!(!cached(&dir, &["all"]));
    assert!(cached(&dir, &["all"]));
    dir.write("one", "changed");
    assert!(!cached(&dir, &["all"]));
}

#[cfg(unix)]
#[test]
fn failed_force_run_invalidates_previous_success() {
    let dir = TempDir::new("cache-failure");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    cache = {
        inputs = {"src"},
    },
    run = "test ! -e fail",
})
"#,
    );
    dir.write("src", "initial");
    assert!(!cached(&dir, &[]));
    assert!(cached(&dir, &[]));

    let marker = dir.write("fail", "");
    assert!(!bk_in(dir.path(), &["--rerun"]).status.success());
    fs::remove_file(marker).unwrap();
    assert!(!cached(&dir, &[]));
}

#[test]
fn concurrent_processes_run_once() {
    let dir = TempDir::new("cache-concurrent");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    cache = {
        env = {"BK_TEST_VALUE"},
    },
    run = "echo run >> log",
})
"#,
    );

    let children: Vec<_> = (0..3)
        .map(|_| {
            Command::new(env!("CARGO_BIN_EXE_bk"))
                .current_dir(dir.path())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();

    let mut hits = 0;
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        hits += usize::from(stdout(&out).contains("[cached]"));
    }
    assert_eq!(hits, 2);

    let log = fs::read_to_string(dir.path().join("log")).unwrap();
    assert_eq!(log.lines().count(), 1);
}

#[test]
fn invalid_declarations_fail_at_load() {
    let dir = TempDir::new("cache-invalid");
    for (run, cache, expected) in [
        ("function() end", "inputs = {'src'}", "shell command"),
        ("'echo'", "outputs = {'dist'}", "inputs or env"),
        ("'echo'", "inputs = {'!src'}", "positive"),
        ("'echo'", "env = {'FOO*'}", "exact"),
        ("'echo'", "inputs = {'src'}, hash = 'invalid'", "invalid"),
    ] {
        let script = format!(
            r#"
task("bad", {{
    run = {run},
    cache = {{ {cache} }},
}})
"#
        );
        dir.write("baursak.lua", &script);
        let out = bk_in(dir.path(), &["--list"]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains(expected), "{}", stderr(&out));
    }
}

#[cfg(unix)]
#[test]
fn undeclared_environment_is_inherited_and_resolved_command_is_tracked() {
    let dir = TempDir::new("cache-inherit");
    dir.write(
        "baursak.lua",
        r#"
task("inherited", {
    cache = {
        inputs = {"src"},
    },
    run = "printenv BK_TEST_VALUE",
})

task("resolved", {
    cache = {
        inputs = {"src"},
    },
    run = "echo ${BK_TEST_VALUE}",
})
"#,
    );
    dir.write("src", "");
    assert!(invoke(&dir, &["inherited"], Some("first")).contains("first"));
    assert!(invoke(&dir, &["inherited"], Some("second")).contains("[cached]"));
    assert!(invoke(&dir, &["-r", "inherited"], Some("second")).contains("second"));

    assert!(invoke(&dir, &["resolved"], Some("first")).contains("first"));
    assert!(invoke(&dir, &["resolved"], Some("second")).contains("second"));
}

#[test]
fn shared_dependency_runs_once_before_downstream_input_check() {
    let dir = TempDir::new("cache-shared");
    dir.write(
        "baursak.lua",
        r#"
task("gen", {
    cache = {
        inputs = {"src"},
        outputs = {"product"},
    },
    run = "echo more >> product",
})

task("top", {
    depends = {"gen", "gen"},
    cache = {
        inputs = {"product"},
    },
    run = "echo top",
})
"#,
    );
    dir.write("src", "first");

    let run = invoke(&dir, &["top"], None);
    assert_eq!(run.matches("[cached] gen").count(), 1);
    assert!(!run.contains("[cached] top"));
    assert!(invoke(&dir, &["top"], None).contains("[cached] top"));

    dir.write("src", "second");
    assert!(!invoke(&dir, &["top"], None).contains("[cached] top"));
}
