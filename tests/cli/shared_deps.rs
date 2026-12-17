use super::*;

#[test]
fn diamond_shares_defaulted_dependencies_through_both_alias_forms() {
    let dir = TempDir::new("diamond");
    dir.write(
        "baursak.lua",
        r#"
task("sdl", {
    aliases = {"lib"},
    args = {{name = "mode", default = "Debug"}},
    run = function(args)
        sh("echo " .. args.mode .. " >> builds")
    end,
})
alias("library", "lib")

task("game", {depends = {"sdl", "library"}})
task("editor", {depends = {"lib"}})
task("all", {depends = {"game", "editor"}})
"#,
    );

    for (count, args) in [vec!["all"], vec!["-r", "all"]].iter().enumerate() {
        let out = bk_in(dir.path(), args);
        assert!(out.status.success(), "{}", stderr(&out));
        let builds = fs::read_to_string(dir.path().join("builds")).unwrap();
        assert_eq!(builds.lines().count(), count + 1);
        assert!(builds.contains("Debug"));
    }
}

#[test]
fn repeated_run_keeps_actions_and_shares_only_matching_dependency_contexts() {
    let dir = TempDir::new("shared-nested");
    dir.write("config", "BK_CONTEXT=A");
    dir.write(
        "baursak.lua",
        r#"
task("prepare", {
    dotenv = "config",
    run = function(args) print("prepare " .. args.BK_CONTEXT) end,
})
task("build", {
    depends = {"prepare"},
    run = function() print("build") end,
})
task("all", function()
    run("build")
    run("build")
    assert(io.open("config", "w")):write("BK_CONTEXT=B"):close()
    run("build")
end)
"#,
    );

    let out = bk_in(dir.path(), &["all"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        ["prepare A", "build", "build", "prepare B", "build"]
    );
}

#[test]
fn mixed_parents_keep_the_shared_trace_under_their_own_alias() {
    let dir = TempDir::new("shared-trace");
    dir.write(
        "baursak.lua",
        r#"
task("gen", {aliases = {"g"}, run = function() print("generated") end})
task("plain", {depends = {"gen"}})

for _, name in ipairs({"first", "second"}) do
    task(name, {
        depends = {name == "first" and "g" or "gen"},
        cache = {inputs = {"baursak.lua"}},
        run = function() print("built") end,
    })
end
task("all", {depends = {"plain", "first", "second"}})
"#,
    );

    for (args, hits) in [(vec!["all"], 0), (vec!["all"], 2), (vec!["-r", "all"], 0)] {
        let out = bk_in(dir.path(), &args);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(stdout(&out).matches("generated").count(), 1);
        assert_eq!(stdout(&out).matches("[cached]").count(), hits);
    }
}

#[test]
fn failed_dependency_does_not_count_as_completed() {
    let dir = TempDir::new("shared-failure");
    dir.write(
        "baursak.lua",
        r#"
local attempts = 0
task("prepare", function()
    attempts = attempts + 1
    if attempts == 1 then error("failed") end
end)
task("build", {depends = {"prepare"}})
task("all", function()
    assert(not pcall(run, "build"))
    run("build")
    run("build")
    assert(attempts == 2)
end)
"#,
    );

    let out = bk_in(dir.path(), &["all"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn cached_siblings_can_wait_for_each_other_but_never_deadlock() {
    let dir = TempDir::new("shared-cycle");
    dir.write(
        "baursak.lua",
        r#"
local cache = {inputs = {"baursak.lua"}}
task("all", {depends = {"a", "b"}})
task("needs_a", {depends = {"a"}})
task("needs_b", {depends = {"b"}})

task("a", {cache = cache, run = function() run("needs_b") end})
task("b", {cache = cache, run = function()
    if fs.exists("cycle") then run("needs_a") end
    print("b ran")
end})
"#,
    );

    let out = bk_in(dir.path(), &["-r", "all"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).matches("b ran").count(), 1);

    dir.write("cycle", "");
    let out = bk_in(dir.path(), &["-r", "all"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("dependency cycle"),
        "{}",
        stderr(&out)
    );
}
