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
    args = {"target", {name = "extra", optional = true}},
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

    let metadata = fs::read_dir(dir.path().join(".baursak/cache/v2"))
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
        ("nil", "inputs = {'src'}", "shell command"),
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
    assert!(!run.contains("[cached] gen"));
    assert_eq!(
        fs::read_to_string(dir.path().join("product"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(!run.contains("[cached] top"));
    assert!(invoke(&dir, &["top"], None).contains("[cached] top"));

    dir.write("src", "second");
    assert!(!invoke(&dir, &["top"], None).contains("[cached] top"));
}

#[test]
fn lua_values_and_metadata_change_without_editing_the_taskfile() {
    for (name, setup, run) in [
        ("global", "MESSAGE = value", "function() print(MESSAGE) end"),
        (
            "lambda",
            "local t = {get = function() return value end}; t.self = t",
            "function() print(t.self.get()) end",
        ),
        (
            "bytecode",
            "local f = assert(load('print(' .. string.format('%q', value) .. ')'))",
            "f",
        ),
        ("metadata", "description = value", "function() end"),
    ] {
        let dir = TempDir::new(name);
        dir.write(
            "baursak.lua",
            &format!(
                r#"
local value = os.getenv("BK_TEST_VALUE")
{setup}
task("build", {{
    description = description,
    cache = {{ inputs = {{"source"}} }},
    run = {run},
}})
"#
            ),
        );
        let run = |value| invoke(&dir, &[], Some(value));
        for value in ["secret-one", "secret-two"] {
            let first = run(value);
            assert!(!first.contains("[cached]"), "{name}");
            if name != "metadata" {
                assert!(first.contains(value));
            }
            assert_eq!(run(value).trim(), "[cached] build", "{name}");
        }
    }
}

#[test]
fn require_tracks_resolution_and_transitive_files_at_load_and_at_run() {
    for load in [true, false] {
        let dir = TempDir::new("modules");
        let require = "local helper = require('helper')";
        let (before, inside) = if load { (require, "") } else { ("", require) };
        dir.write(
            "baursak.lua",
            &format!(
                r#"
{before}
task("build", {{
    cache = {{ inputs = {{"src"}} }},
    run = function()
        {inside}
        print(helper())
    end
}})
"#
            ),
        );
        dir.write(
            "helper.lua",
            "local x = require('nested'); return function() return x end",
        );
        let check = |value: &str| {
            assert_eq!(invoke(&dir, &[], None).trim(), value);
            assert_eq!(invoke(&dir, &[], None).trim(), "[cached] build");
        };
        dir.write("nested.lua", "return 'one'");
        check("one");
        dir.write("nested.lua", "return 'two'");
        check("two");
        dir.write(".baursak/nested.lua", "return 'two'");
        check("two");
        dir.write("helper.lua", "return function() return 'three' end");
        check("three");
    }
}

#[test]
fn nested_aliases_and_arguments_validate_the_entire_observed_tree() {
    let dir = TempDir::new("observed");
    dir.write(
        "baursak.lua",
        r#"
local cache = {inputs = {"unused"}}
task("top", {cache = cache, args = {"msg"}, run = function(env)
    print("top ran")
    run("bridge", {msg = env.msg})
end})
task("bridge", function(env)
    print("bridge ran")
    run("short", {msg = env.msg})
end)
alias("short", "middle")
task("middle", {cache = cache, run = function(env)
    print("middle ran", env.msg)
    run("leaf")
end})
task("leaf", {
    cache = {inputs = {"src"}, env = {"BK_TEST_VALUE"}, outputs = {"out"}},
    run = "echo fixed > out"
})
"#,
    );
    let check = |msg: &str, value: &str| {
        let args = ["top", msg];
        let first = invoke(&dir, &args, Some(value));
        assert_eq!(first.matches("bridge ran").count(), 1, "{first}");
        assert!(first.contains(msg), "{first}");
        assert_eq!(invoke(&dir, &args, Some(value)).trim(), "[cached] top");
    };
    dir.write("src", "one");
    check("private-argument", "private-value");
    dir.write("src", "two");
    check("private-argument", "private-value");
    dir.write("out", "wrong");
    check("private-argument", "private-value");
    check("private-argument", "changed");
    for entry in fs::read_dir(dir.path().join(".baursak/cache/v2")).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("private-"));
    }
    check("next", "changed");
    let forced = invoke(&dir, &["-r", "top", "next"], Some("changed"));
    assert!(!forced.contains("[cached]"));
    assert_eq!(forced.matches("bridge ran").count(), 1);
}

#[test]
fn shell_parent_compares_ordered_dependencies_even_with_identical_outputs() {
    let dir = TempDir::new("shell-parent");
    dir.write(
        "baursak.lua",
        r#"
local value = os.getenv("BK_TEST_VALUE")
task("child", {cache = { inputs = {"src"}, outputs = {"out"} }, run = function()
    local f = assert(io.open("out", "w"))
    f:write("same")
    f:close()
end})
task("plain", function() print("plain", value) end)
task("top", {depends = {"child", "plain"}, cache = {inputs = {"out"}}, run = "echo parent"})
"#,
    );
    for (source, value) in [("a", "one"), ("b", "one"), ("b", "two")] {
        dir.write("src", source);
        let run = || invoke(&dir, &["top"], Some(value));
        assert!(run().contains("echo parent"));
        let warm = run();
        assert!(warm.contains("plain"));
        assert!(warm.contains("[cached] top"));
    }
}

#[test]
fn dynamic_targets_can_change_or_disappear_with_unchanged_source() {
    let dir = TempDir::new("targets");
    dir.write(
        "baursak.lua",
        r#"
local choice = os.getenv("BK_TEST_VALUE")
if choice then alias("selected", choice) end
task("a", "echo first")
task("b", "echo second")
task("top", {cache = {inputs = {"src"}}, run = function() run("selected") end})
"#,
    );
    for choice in ["a", "b"] {
        assert!(!invoke(&dir, &["top"], Some(choice)).contains("[cached]"));
        assert_eq!(invoke(&dir, &["top"], Some(choice)).trim(), "[cached] top");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .arg("top")
        .env_remove("BK_TEST_VALUE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("selected"));
}

#[test]
fn opaque_values_and_caught_failures_disable_ancestors_without_inspection() {
    let dir = TempDir::new("opaque");
    for setup in [
        "local x = coroutine.create(function() end)",
        "local x = setmetatable({}, {__pairs = function() error('called') end})",
        "local x = io.open('baursak.lua')",
        "local x = string.gmatch('abc', '.')",
    ] {
        dir.write(
            "baursak.lua",
            &format!(
                r#"
{setup}
task("inner", function() assert(x) end)
task("top", {{cache = {{inputs = {{"src"}}}}, run = function() run("inner") end}})
"#
            ),
        );
        assert!(!cached(&dir, &["top"]));
        assert!(!cached(&dir, &["top"]));
    }
    dir.write(
        "baursak.lua",
        r#"
task("top", {cache = {inputs = {"src"}}, run = function() assert(not pcall(run,"missing")) end})
"#,
    );
    assert!(!cached(&dir, &[]));
    assert!(!cached(&dir, &[]));
}

#[test]
fn lua_failure_and_cycles_leave_no_reusable_entry() {
    let dir = TempDir::new("lua-failure");
    dir.write(
        "baursak.lua",
        r#"
local cache = {inputs = {"src"}}
task("a", {cache = cache, run = function()
    if io.open("fail") then run("b") end
end})
task("b", {cache = cache, depends = {"a"}, run = function() end})
task("loop", {depends = {"loop"}})
"#,
    );
    assert!(!cached(&dir, &[]));
    assert!(cached(&dir, &[]));
    let marker = dir.write("fail", "");
    for task in ["a", "loop"] {
        let out = bk_in(dir.path(), &["-r", task]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("cycle"), "{}", stderr(&out));
    }
    fs::remove_file(marker).unwrap();
    assert!(!cached(&dir, &[]));
    assert!(cached(&dir, &[]));
}

#[test]
fn nested_shell_tracks_substitution_and_changed_declared_edges() {
    let dir = TempDir::new("shell-edges");
    dir.write(
        "baursak.lua",
        r#"
local mode = os.getenv("BK_TEST_VALUE")
local deps = mode == "reverse" and {"b", "a"} or mode == "remove" and {"a"} or {"a", "b"}
task("a", "echo a")
task("b", "echo b")
task("group", {depends = deps})
task("shell", "echo ${BK_TEST_VALUE}")
task("top", {cache = {inputs = {"src"}}, run = function() run("group") end})
task("other", {cache = {inputs = {"src"}}, run = function() run("shell") end})
"#,
    );
    for mode in ["normal", "reverse", "remove"] {
        for name in ["top", "other"] {
            let run = || invoke(&dir, &[name], Some(mode));
            assert!(!run().contains("[cached]"));
            assert_eq!(run().trim(), format!("[cached] {name}"));
        }
    }
}

#[test]
fn opaque_module_exports_and_custom_loaders_disable_reuse() {
    let dir = TempDir::new("opaque-module");
    dir.write("opaque.lua", "return coroutine.create(function() end)");
    dir.write(
        "baursak.lua",
        r#"
task("top", {cache = {inputs = {"src"}}, run = function() assert(require("opaque")) end})
"#,
    );
    assert!(!cached(&dir, &[]));
    assert!(!cached(&dir, &[]));
    dir.write("opaque.lua", "return 'file'");
    dir.write(
        "baursak.lua",
        r#"
table.insert(package.searchers, 1, function() return function() return "custom" end end)
task("top", {cache = {inputs = {"src"}}, run = function() print((require("opaque"))) end})
"#,
    );
    for _ in 0..2 {
        assert_eq!(invoke(&dir, &[], None).trim(), "custom");
    }
}

#[test]
fn shell_defaults_share_cache_entries_across_invocations() {
    let dir = TempDir::new("shell-defaults");
    dir.write(
        "baursak.lua",
        r#"
alias("make", "build")
task("build", {
    args = {{name = "BK_TEST_VALUE", default = "Debug"}},
    cache = {inputs = {"src"}},
    quiet = true,
    run = "echo mode-${BK_TEST_VALUE}-end",
})
task("group", {depends = {"make"}})
task("caller", function()
    run("make", {BK_TEST_VALUE = "Debug"})
    run("build", {"Debug"})
end)
"#,
    );
    assert_eq!(
        invoke(&dir, &["group"], Some("env")).trim(),
        "mode-Debug-end"
    );
    assert!(cached(&dir, &["make", "Debug"]));
    assert_eq!(
        invoke(&dir, &["caller"], None)
            .matches("[cached] build")
            .count(),
        2
    );
    assert_eq!(invoke(&dir, &["build", ""], None).trim(), "mode--end");
    assert!(!cached(&dir, &["build"]));
}

#[test]
fn nested_lua_cache_tracks_declarations_with_unchanged_source() {
    let dir = TempDir::new("nested-defaults");
    dir.write(
        "baursak.lua",
        r#"
local mode = os.getenv("BK_TEST_VALUE")
task("child", {
    args = {{name = "mode", default = mode}},
    cache = {inputs = {"src"}},
    run = function(a) print("child-" .. a.mode) end,
})
task("parent", {cache = {inputs = {"src"}}, run = function() run("child") end})
"#,
    );
    for mode in ["Debug", "Release", ""] {
        assert_eq!(
            invoke(&dir, &["parent"], Some(mode)).trim(),
            format!("child-{mode}")
        );
        assert_eq!(
            invoke(&dir, &["parent"], Some(mode)).trim(),
            "[cached] parent"
        );
        assert_eq!(
            invoke(&dir, &["child", mode], Some(mode)).trim(),
            "[cached] child"
        );
    }
}

#[test]
fn depfile_replaces_literal_inputs_and_keeps_discovery_inputs() {
    let dir = TempDir::new("depfile");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    working_dir = "app",
    cache = { inputs = {"source"}, depfile = fs.path("build.d"), hash = "content" },
    run = function()
        fs.write("build.d", "ignored: " .. fs.read("source"))
    end,
})
"#,
    );
    dir.write("app/source", r"a\ [x] a\ [x]");
    dir.write("app/a [x]", "one");
    assert!(!cached(&dir, &["build"]));
    fs::remove_file(dir.path().join("app/build.d")).unwrap();
    dir.write("app/a x", "unrelated");
    assert!(cached(&dir, &["build"]));

    dir.write("app/a [x]", "two");
    let out = bk_in(dir.path(), &["--explain", "build"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("depfile inputs changed"));

    dir.write("app/source", "../new");
    dir.write("new", "first");
    assert!(!cached(&dir, &["build"]));
    dir.write("app/a [x]", "obsolete");
    assert!(cached(&dir, &["build"]));

    fs::remove_file(dir.path().join("new")).unwrap();
    assert!(!cached(&dir, &["build"]));
    assert!(!cached(&dir, &["build"]));
}

#[test]
fn depfile_is_required_after_every_successful_action() {
    let dir = TempDir::new("depfile-errors");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    cache = { depfile = "deps.d" },
    run = function()
        if fs.exists("rule") then fs.write("deps.d", fs.read("rule")) end
        if fs.exists("fail") then error("failed action") end
    end,
})
"#,
    );
    let fail = || {
        let out = bk_in(dir.path(), &["--rerun", "build"]);
        assert!(!out.status.success());
        stderr(&out)
    };

    assert!(fail().contains("deps.d"));
    dir.write("rule", "broken");
    assert!(fail().contains("expected target"));
    dir.write("rule", "out: rule");
    assert!(!cached(&dir, &["build"]));
    assert!(cached(&dir, &["build"]));

    dir.write("fail", "");
    assert!(fail().contains("failed action"));
    fs::remove_file(dir.path().join("fail")).unwrap();
    assert!(!cached(&dir, &["build"]));
    fs::remove_file(dir.path().join("rule")).unwrap();
    assert!(fail().contains("not updated"));
}

#[test]
fn shared_shell_depfile_invalidates_both_parents() {
    let dir = TempDir::new("shared-depfile");
    dir.write(
        "baursak.lua",
        r#"
task("gen", { cache = {depfile = "gen.d"}, run = "echo out: header > gen.d" })
for _, name in ipairs({"a", "b"}) do
    task(name, {depends = {"gen"}, cache = {inputs = {"baursak.lua"}}, run = "echo parent"})
end
task("both", {depends = {"a", "b"}})
"#,
    );
    dir.write("header", "first");
    assert_eq!(invoke(&dir, &["both"], None).matches("[cached]").count(), 0);
    assert_eq!(invoke(&dir, &["both"], None).matches("[cached]").count(), 3);
    dir.write("header", "second");
    assert!(!cached(&dir, &["both"]));
}
