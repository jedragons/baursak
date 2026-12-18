use super::*;

fn course() -> TempDir {
    let dir = TempDir::new("workspace");
    dir.write(
        "baursak/workspace.lua",
        r#"
        return {
            members = { "courses/*", "courses/*/practice-*", "!courses/ignored" },
            aliases = { pm = "courses/programming" },
        }
    "#,
    );
    dir.write(
        "baursak.lua",
        r#"
        task("root", function() print("root task") end)
        task("all", { depends = { "//courses/**:report-all" } })
        task("nested", function()
            run("//pm/practice-4:db:up", { name = "one two" }, {async=true}):wait()
        end)
    "#,
    );
    dir.write("baursak/util.lua", "return 'shared'");
    dir.write(
        "courses/programming/baursak.lua",
        r#"
        local util = require("util")
        task("report", {args={"n"}, run=function(a)
            print(util, a.n)
            fs.touch("report-" .. a.n)
        end})
        task("report-all",function() print("course reports") end)
        task("test",function() print("parent test") end)
    "#,
    );
    dir.write(
        "courses/programming/practice-4/.baursak/tasks.lua",
        r#"
        task("test", function() print("practice test") end)
        task("db:up", {args={"name"},run=function(a) fs.touch(a.name) end})
        task("_secret", function() error("private action") end)
    "#,
    );
    dir.write("courses/programming/practice-4/src/main.txt", "");
    dir.write(
        "courses/other/baursak.lua",
        r#"
        task("report-all",function() print("other reports") end)
    "#,
    );
    dir.write("courses/ignored/baursak.lua", "error('excluded')");
    dir
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = bk_in(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {} {}",
        stdout(&out),
        stderr(&out)
    );
    stdout(&out)
}

#[test]
fn lookup_stops_at_root_and_qualified_names_are_exact() {
    let d = course();
    let sub = d.path().join("courses/programming/practice-4/src");
    assert!(ok(&sub, &["test"]).contains("practice test"));
    assert!(ok(&sub, &[":test"]).contains("practice test"));
    assert!(ok(&sub, &["report", "4"]).contains("shared"));
    assert!(d.path().join("courses/programming/report-4").exists());
    assert!(ok(&sub, &["../:test"]).contains("parent test"));
    assert!(ok(&sub, &["//:root"]).contains("root task"));
    assert!(ok(&sub, &["//pm:test"]).contains("parent test"));
    for name in [
        ":report",
        "//pm/practice-4:report",
        "//pm/practice-4:_secret",
        "//courses/ignored:test",
        "//../:test",
    ] {
        let out = bk_in(&sub, &[name, "3"]);
        assert!(!out.status.success(), "{name}");
        assert!(!stderr(&out).contains("private action"));
    }
    assert!(!d.path().join("courses/programming/report-3").exists());
}

#[test]
fn discovery_does_not_evaluate_members_and_honors_nested_boundaries() {
    let d = course();
    d.write("courses/other/baursak.lua", "error('not loaded')");
    d.write(
        "courses/other/baursak/native/build.lua",
        "error('no build')",
    );
    d.write(
        "courses/nested/baursak/workspace.lua",
        "return {members={'*'}}",
    );
    d.write("courses/nested/baursak.lua", "task('inner', {})");
    let names = ok(d.path(), &["--members"]);
    assert_eq!(
        names.lines().collect::<Vec<_>>(),
        [
            "//courses/other",
            "//courses/programming",
            "//courses/programming/practice-4"
        ]
    );
    assert!(ok(d.path(), &["//pm:test"]).contains("parent test"));
    let out = bk_in(&d.path().join("courses/nested"), &["root"]);
    assert!(!out.status.success());
}

#[test]
fn globs_and_cross_project_calls_keep_arguments_and_do_not_repeat_parents() {
    let d = course();
    for args in [&["-j", "1", "//courses/**:report-all"][..], &["all"]] {
        let text = ok(d.path(), args);
        assert_eq!(text.matches("course reports").count(), 1, "{text}");
        assert_eq!(text.matches("other reports").count(), 1, "{text}");
    }
    assert!(!bk_in(d.path(), &["//courses/**:absent"]).status.success());
    ok(d.path(), &["nested"]);
    assert!(
        d.path()
            .join("courses/programming/practice-4/one two")
            .exists()
    );
    let text = ok(d.path(), &["--list", "--all"]);
    assert!(text.contains("//courses/programming/practice-4") && text.contains("db:up"));
    assert!(!text.contains("_secret"));
}

#[test]
fn member_cycles_fail_with_a_path() {
    let d = course();
    d.write("baursak.lua", r#"task("build", {depends={"//pm:build"}})"#);
    d.write(
        "courses/programming/baursak.lua",
        r#"task("build", {depends={"//:build"}})"#,
    );
    let out = bk_in(d.path(), &["build"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("cycle"), "{}", stderr(&out));
}

#[test]
fn doctor_groups_equal_results_at_the_root_and_is_local_elsewhere() {
    let d = course();
    d.write("baursak/doctor.lua", "tool('missing-root-requirement')");
    for member in ["courses/programming", "courses/other"] {
        d.write(
            &format!("{member}/baursak/doctor.lua"),
            "tool('common',{check=function() return true end})",
        );
    }
    d.write(
        "courses/programming/practice-4/baursak/doctor.lua",
        "tool('missing-from-practice')",
    );
    let root = bk_in(d.path(), &["--doctor"]);
    assert!(!root.status.success());
    assert!(stdout(&root).contains("2 projects"), "{}", stdout(&root));
    assert!(stderr(&root).contains("missing-root-requirement"));
    assert!(stderr(&root).contains("//courses/programming/practice-4"));
    let local = ok(&d.path().join("courses/programming"), &["--doctor"]);
    assert!(local.contains("common"));
    let inner = bk_in(
        &d.path().join("courses/programming/practice-4/src"),
        &["--doctor"],
    );
    assert!(stderr(&inner).contains("missing-from-practice"));
    assert!(!stderr(&inner).contains("missing-root-requirement"));
}

#[test]
fn filtered_doctor_follows_workspace_dependencies_without_running_them() {
    let d = course();
    d.write("courses/programming/baursak.lua", r#"
        tool("missing-tool-required-by-parent")
        task("report-all", {tools={"missing-tool-required-by-parent"}, run=function() error("executed") end})
    "#);
    let output = bk_in(d.path(), &["--doctor", "all"]);
    let err = stderr(&output);
    assert!(!output.status.success());
    assert!(
        err.contains("missing-tool-required-by-parent") && err.contains("//courses/programming"),
        "{err}"
    );
    assert!(!err.contains("executed"));
}

#[test]
fn shared_member_dependency_runs_once_but_explicit_calls_repeat() {
    let d = course();
    d.write(
        "baursak.lua",
        r#"
        task("both", {depends={"//courses/other:build", "//pm:build"}})
        task("twice", function()
            run("//pm/practice-4:shared")
            run("//pm/practice-4:shared")
        end)
    "#,
    );
    for project in ["other", "programming"] {
        d.write(
            &format!("courses/{project}/baursak.lua"),
            r#"task("build", {depends={"//pm/practice-4:shared"}})"#,
        );
    }
    d.write(
        "courses/programming/practice-4/.baursak/tasks.lua",
        r#"task("shared", function() print("shared-action") end)"#,
    );
    for (name, count) in [("both", 1), ("both", 1), ("twice", 2)] {
        let text = ok(d.path(), &[name]);
        assert_eq!(text.matches("shared-action").count(), count, "{text}");
    }
}

#[test]
fn parallel_output_identifies_the_member_on_both_streams() {
    let dir = course();
    for member in ["other", "programming"] {
        dir.write(
            &format!("courses/{member}/baursak.lua"),
            r#"
            task("test", function()
                print("first")
                io.stderr:write("warning\n")
                io.stdout:write("[//other:task] data\nlast")
            end)
            "#,
        );
    }

    let run = |color: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bk"));
        cmd.current_dir(dir.path()).arg("//courses/*:test");
        if color {
            cmd.env_remove("NO_COLOR").env("CLICOLOR_FORCE", "1");
        } else {
            cmd.env("NO_COLOR", "1").env("CLICOLOR_FORCE", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        (stdout(&out), stderr(&out))
    };

    let (plain, errors) = run(false);
    let (color, diagnostics) = run(true);
    let mut colors = std::collections::BTreeSet::new();
    for member in ["other", "programming"] {
        let tag = format!("[//courses/{member}:test]");
        for line in ["first", "[//other:task] data", "last"] {
            assert!(
                plain.lines().any(|s| s == format!("{tag} {line}")),
                "{plain}"
            );
        }
        assert!(
            errors.lines().any(|s| s == format!("{tag} warning")),
            "{errors}"
        );
        let style = color
            .lines()
            .find_map(|s| s.strip_suffix(&format!("{tag}\x1b[0m first")))
            .unwrap();
        assert!(style.starts_with("\x1b["), "{color:?}");
        assert!(diagnostics.contains(&format!("{style}{tag}\x1b[0m warning")));
        colors.insert(style);
    }
    assert_eq!(colors.len(), 2);
}

#[test]
fn nested_calls_show_the_actual_project_once_and_keep_command_output_separate() {
    let dir = course();
    dir.write(
        "baursak.lua",
        r#"task("all", { depends = {"//courses/other:build"} })"#,
    );
    dir.write(
        "courses/other/baursak.lua",
        r#"
        task("build", function()
            run("//pm:compile", {}, {async=true}):wait()
        end)
    "#,
    );
    dir.write(
        "courses/programming/baursak.lua",
        r#"
        task("compile", function()
            sh("echo compiled")
            print("done")
        end)
    "#,
    );

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .env_remove("CLICOLOR_FORCE")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
            .lines()
            .map(|line| line.trim_end().to_owned())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        run(&["all"]),
        [
            "[//courses/programming:compile] $ echo compiled",
            "[//courses/programming:compile] compiled",
            "[//courses/programming:compile] done"
        ]
    );
    for args in [&["//pm:compile"][..], &["-j", "1", "//courses/*:compile"]] {
        assert_eq!(
            run(args),
            [
                "[//courses/programming:compile] $ echo compiled",
                "compiled",
                "done"
            ]
        );
    }
}

#[test]
fn cached_tasks_use_command_labels() {
    let dir = course();
    dir.write("courses/programming/input", "ready");
    dir.write(
        "courses/programming/baursak.lua",
        r#"
        task("report:1", "echo building")
        task("report:2", {
            cache = { inputs = {"input"}, outputs = {"report.txt"} },
            run = function() fs.write("report.txt", "done") end,
        })
        task("reports", {depends = {"report:1", "report:2"}})
    "#,
    );
    ok(dir.path(), &["//pm:report:2"]);

    for selector in ["//pm:reports", "//courses/*:reports"] {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .env_remove("NO_COLOR")
            .env("CLICOLOR_FORCE", "1")
            .arg(selector)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));

        let text = stdout(&out);
        let style = text
            .lines()
            .find_map(|line| {
                line.strip_suffix("[//courses/programming:report:1]\x1b[0m $ echo building")
            })
            .unwrap();
        assert!(style.starts_with("\x1b["), "{text:?}");
        let expected = format!("{style}[//courses/programming:report:2]\x1b[0m [cached]");
        assert!(text.lines().any(|line| line == expected), "{text:?}");
    }

    let plain = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .args(["-j", "1", "//courses/*:report:2"])
        .output()
        .unwrap();
    assert!(plain.status.success(), "{}", stderr(&plain));
    assert_eq!(
        stdout(&plain).trim(),
        "[//courses/programming:report:2] [cached]"
    );
}
