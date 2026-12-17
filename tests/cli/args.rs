use super::*;

#[test]
fn lua_defaults_and_optional_values_override_environment() {
    let dir = TempDir::new("args-lua");
    dir.write("baursak.lua", r#"
alias("make", "build")
task("build", {
    aliases = {"b"},
    args = {
        "target", {name = "description"},
        {name = "BK_NOTE", optional = true},
        {name = "BK_MODE", default = "Debug"},
        {name = "BK_SUFFIX", default = ""},
    },
    run = function(a)
        print(table.concat({a.target, a.description, a.BK_NOTE or "nil", a.BK_MODE, a.BK_SUFFIX}, "|"))
    end,
})
task("caller", function()
    run("make", {"app", "first"})
    run("b", {target = "app", description = "second", BK_MODE = ""})
    run("build", {"app", "third", "", "Release", "!"})
    run("build", {"app", "fourth", [4] = "Fast"})
end)
"#);
    let invoke = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .args(args)
            .env("BK_NOTE", "env")
            .env("BK_MODE", "env")
            .env("BK_SUFFIX", "env")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out).lines().map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(invoke(&["make", "app", "cli"]), ["app|cli|nil|Debug|"]);
    assert_eq!(invoke(&["b", "app", "cli", "", ""]), ["app|cli|||"]);
    assert_eq!(
        invoke(&["caller"]),
        [
            "app|first|nil|Debug|",
            "app|second|nil||",
            "app|third||Release|!",
            "app|fourth|nil|Fast|"
        ]
    );
}

#[test]
fn required_arguments_must_come_first_even_in_unused_tasks() {
    let dir = TempDir::new("args-order");
    for optional in [
        r#"{name="a", optional=true}"#,
        r#"{name="a", default="x"}"#,
        r#"{name="a", default=""}"#,
    ] {
        for required in [r#""late""#, r#"{name="late"}"#] {
            dir.write(
                "baursak.lua",
                &format!(
                    r#"
task("other", function() print("ran") end)
task("broken", {{args = {{{optional}, {required}}}}})
"#
                ),
            );
            for command in ["--list", "other"] {
                let out = bk_in(dir.path(), &[command]);
                assert!(!out.status.success());
                assert!(!stdout(&out).contains("ran"));
                let error = stderr(&out);
                assert!(
                    error.contains("broken")
                        && error.contains("required argument `late` must come before optional"),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn malformed_declarations_fail_at_load_time() {
    let dir = TempDir::new("args-invalid");
    for args in [
        r#"{{name="mode", optional=true, default=""}}"#,
        r#"{{name="mode", default=42}}"#,
        r#"{{name="mode", optional="true"}}"#,
        r#"{{name="mode", required=true}}"#,
        r#"{{default="x"}}"#,
        r#"{false}"#,
        r#"{name="mode"}"#,
        r#"{"x", [3]="z"}"#,
    ] {
        dir.write(
            "baursak.lua",
            &format!(r#"task("broken", {{args = {args}}})"#),
        );
        let out = bk_in(dir.path(), &["--list"]);
        assert!(!out.status.success(), "{args}");
        assert!(stderr(&out).contains("invalid args"), "{}", stderr(&out));
        if args.contains("optional=true") {
            assert!(stderr(&out).contains("both optional=true and a default"));
        }
    }
}

#[test]
fn duplicate_argument_declarations_fail_during_registration() {
    let dir = TempDir::new("args-duplicate");
    dir.write(
        "baursak.lua",
        r#"task("broken", {args = {"x", {name="x", default="x"}}})"#,
    );
    let out = bk_in(dir.path(), &["--list"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("duplicate argument `x`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn invalid_calls_fail_before_dependencies_and_cache() {
    let dir = TempDir::new("args-validation");
    dir.write(
        "baursak.lua",
        r#"
task("side_effect", function() print("ran") end)
alias("make", "build")
task("build", {
    aliases = {"b"},
    args = {"BK_TARGET", {name="BK_MODE"}},
    depends = {"side_effect"},
    cache = {inputs = {"src"}},
    run = "echo built",
})
task("group", {depends = {"side_effect", "nested"}})
task("nested", {depends = {"make"}})
task("missing", function() run("b", {BK_TARGET = ""}) end)
task("unknown", function() run("make", {typo = "value"}) end)
task("duplicate", function() run("build", {"a", BK_TARGET = "b"}) end)
task("extra", function() run("make", {"a", "b", "c"}) end)
task("bad_type", function() run("build", {BK_TARGET = false}) end)
"#,
    );
    let cases: &[(&[&str], &str)] = &[
        (&["build"], "missing required argument `BK_TARGET`"),
        (&["make", ""], "missing required argument `BK_MODE`"),
        (&["b", "a", "b", "c"], "too many positional arguments"),
        (&["group"], "missing required argument `BK_TARGET`"),
        (&["missing"], "missing required argument `BK_MODE`"),
        (&["unknown"], "unknown argument `typo`"),
        (&["duplicate"], "duplicate argument `BK_TARGET`"),
        (&["extra"], "too many positional arguments"),
        (&["bad_type"], "values must be strings"),
    ];
    for (args, expected) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .args(*args)
            .env("BK_TARGET", "env")
            .env("BK_MODE", "env")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert!(
            stderr(&out).contains(expected),
            "{args:?}: {}",
            stderr(&out)
        );
        assert!(out.stdout.is_empty(), "{}", stdout(&out));
        assert!(!dir.path().join(".baursak/cache").exists());
    }
    let valid = bk_in(dir.path(), &["make", "", ""]);
    assert!(valid.status.success(), "{}", stderr(&valid));
    assert!(stdout(&valid).contains("built"));
}

#[test]
fn omitted_schema_is_permissive_and_empty_schema_accepts_nothing() {
    let dir = TempDir::new("args-empty");
    dir.write(
        "baursak.lua",
        r#"
task("open", function(a) print(a.extra or "open") end)
task("closed", {args = {}, run = function() print("closed") end})
task("good", function()
    run("open", {extra = "named"})
    run("closed", {})
end)
task("bad", function() run("closed", {extra = ""}) end)
"#,
    );
    let open = bk_in(dir.path(), &["open", "ignored"]);
    assert!(open.status.success(), "{}", stderr(&open));
    let good = bk_in(dir.path(), &["good"]);
    assert!(good.status.success(), "{}", stderr(&good));
    assert_eq!(
        stdout(&good).lines().collect::<Vec<_>>(),
        ["named", "closed"]
    );
    for args in [&["closed", "extra"][..], &["bad"]] {
        let out = bk_in(dir.path(), args);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("task `closed`"), "{}", stderr(&out));
    }
}
