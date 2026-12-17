use super::*;

fn invoke(dir: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env_remove("BK_DOT_VALUE")
        .env_remove("BK_DOT_OTHER")
        .env("BK_DOT_EMPTY", "")
        .env("BK_DOT_SET", "process")
        .args(args)
        .output()
        .unwrap()
}

fn run(dir: &TempDir, args: &[&str]) -> String {
    let output = invoke(dir, args);
    assert!(output.status.success(), "{}", stderr(&output));
    stdout(&output)
}

#[test]
fn taskfile_scope_and_last_default_are_relative_to_the_defining_file() {
    let dir = TempDir::new("dotenv-path");
    dir.write(".env", "BK_DOT_VALUE=parent");
    dir.write("work/.env", "BK_DOT_VALUE=work");
    dir.write("baursak/dev", "BK_DOT_VALUE=dev");
    dir.write("baursak/prod", "BK_DOT_VALUE=prod");
    dir.write(
        "baursak/tasks.lua",
        r#"
assert(os.getenv("BK_DOT_VALUE") == nil)
dotenv("unused")
dotenv("dev")
local earlier = os.getenv("BK_DOT_VALUE")
task("early", { working_dir = "work", run = function(vars)
    assert(earlier == "dev")
    assert(vars.BK_DOT_VALUE == "prod" and os.getenv("BK_DOT_VALUE") == "prod")
    assert(not pcall(dotenv, "dev"))
end })
dotenv("prod")
task("late", { depends = {"early"}, run = "echo ${BK_DOT_VALUE} > result" })
"#,
    );
    run(&dir, &["late"]);
    assert_eq!(
        fs::read_to_string(dir.path().join("result"))
            .unwrap()
            .trim(),
        "prod"
    );
}

#[test]
fn inherited_values_and_arguments_take_precedence() {
    let dir = TempDir::new("dotenv-args");
    dir.write(
        ".env",
        "BK_DOT_SET=file\nBK_DOT_EMPTY=file\nexport BK_DOT_VALUE='from file'",
    );
    dir.write(
        "baursak.lua",
        r#"
assert(os.getenv("BK_DOT_VALUE") == "from file")
task("child", {run = "echo ${BK_DOT_SET} > result"})
task("parent", {args = {"BK_DOT_VALUE"}, run = function(vars)
    assert(vars.BK_DOT_VALUE == "argument")
    assert(os.getenv("BK_DOT_VALUE") == "from file")
    assert(vars.BK_DOT_EMPTY == "" and os.getenv("BK_DOT_EMPTY") == "")
    assert(vars.BK_DOT_SET == "process" and os.getenv("BK_DOT_SET") == "process")
    run("child", {BK_DOT_SET = "named"})
end})
"#,
    );
    run(&dir, &["parent", "argument"]);
    assert_eq!(
        fs::read_to_string(dir.path().join("result"))
            .unwrap()
            .trim(),
        "named"
    );
}

#[test]
fn parallel_and_nested_tasks_select_one_file_each() {
    let dir = TempDir::new("dotenv-isolation");
    dir.write(".env", "BK_DOT_VALUE=default\nBK_DOT_OTHER=default");
    dir.write("a", "BK_DOT_VALUE=a");
    dir.write("b", "BK_DOT_VALUE=b");
    dir.write(
        "baursak.lua",
        r#"
task("off", {dotenv = false, run = function(v)
    assert(v.BK_DOT_VALUE == nil and os.getenv("BK_DOT_OTHER") == nil)
end})
for _, key in ipairs({"a", "b"}) do
    task(key, {dotenv = key, run = function(v)
        assert(v.BK_DOT_VALUE == key and v.BK_DOT_OTHER == nil)
        assert(os.getenv("BK_DOT_VALUE") == key)
        sh("echo hello")
        run("off")
        assert(os.getenv("BK_DOT_VALUE") == key and os.getenv("BK_DOT_OTHER") == nil)
    end})
end
task("both", {depends = {"a", "b"}, run = function()
    assert(os.getenv("BK_DOT_VALUE") == "default")
end})
"#,
    );
    run(&dir, &["both"]);
}

#[cfg(unix)]
#[test]
fn every_child_process_inherits_the_selected_values() {
    let dir = TempDir::new("dotenv-process");
    dir.write("selected", "BK_DOT_VALUE=child");
    dir.write(
        "baursak.lua",
        r#"
task("shell", {dotenv = "selected", run = "printenv BK_DOT_VALUE > result"})
task("lua", {depends = {"shell"}, dotenv = "selected", run = function()
    sh('test "$BK_DOT_VALUE" = child')
    sh({"sh", "-c", 'test "$BK_DOT_VALUE" = child'})
    assert(os.execute('test "$BK_DOT_VALUE" = child'))
    local pipe = assert(io.popen("printenv BK_DOT_VALUE"))
    assert(pipe:read() == "child" and pipe:close())
end})
"#,
    );
    run(&dir, &["lua"]);
    assert_eq!(
        fs::read_to_string(dir.path().join("result")).unwrap(),
        "child\n"
    );
}

#[test]
fn explicit_files_are_required_and_parser_errors_are_private() {
    let dir = TempDir::new("dotenv-errors");
    dir.write(
        "baursak.lua",
        r#"
dotenv("missing")
task("bad", "echo bad")
task("broken", {dotenv = "invalid", run = "echo bad"})
task("off", {dotenv = false, run = "echo ok"})
"#,
    );
    dir.write(
        "invalid",
        "BK_DOT_VALUE=private-value\nprivate-value malformed",
    );
    run(&dir, &["off"]);
    for (name, path) in [("bad", "missing"), ("broken", "invalid")] {
        let out = invoke(&dir, &[name]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains(path) && stderr(&out).contains("dotenv"));
        assert!(!stderr(&out).contains("private-value"));
    }
}

#[test]
fn nested_cache_tracks_selected_values_and_keeps_them_private() {
    let dir = TempDir::new("dotenv-cache");
    dir.write(
        "baursak.lua",
        r#"
task("shell", {dotenv = "child", run = "echo ${BK_DOT_VALUE} > result"})
task("parent", {cache = {env = {"BK_DOT_VALUE"}}, run = function()
    run("shell")
end})
"#,
    );
    dir.write(".env", "BK_DOT_VALUE=private-parent");
    dir.write("child", "BK_DOT_VALUE=private-child");
    let cached = || {
        let log = run(&dir, &["parent"]);
        assert!(!log.contains("private-"));
        log.contains("[cached] parent")
    };
    assert!(!cached());
    assert!(cached());
    dir.write(
        "child",
        "BK_DOT_VALUE=private-child\nBK_DOT_OTHER=unrelated",
    );
    assert!(cached());
    dir.write("child", "BK_DOT_VALUE=private-next");
    assert!(!cached());
    assert!(cached());
    dir.write(".env", "BK_DOT_VALUE=private-new");
    assert!(!cached());
    for entry in fs::read_dir(dir.path().join(".baursak/cache/v2")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "json") {
            assert!(!fs::read_to_string(path).unwrap().contains("private-"));
        }
    }
    fs::remove_file(dir.path().join("child")).unwrap();
    assert!(!invoke(&dir, &["parent"]).status.success());
}

#[test]
fn shadowed_substitutions_do_not_invalidate_cache() {
    let dir = TempDir::new("dotenv-shadow");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    args = {"BK_DOT_VALUE"},
    cache = {env = {"BK_DOT_EMPTY"}},
    run = "echo ${BK_DOT_VALUE} > result",
})
"#,
    );
    dir.write(".env", "BK_DOT_VALUE=file\nBK_DOT_EMPTY=fallback");
    let build = || run(&dir, &["build", "argument"]);
    assert!(!build().contains("[cached]"));
    dir.write(".env", "BK_DOT_VALUE=changed\nBK_DOT_EMPTY=changed");
    assert!(build().contains("[cached]"));
}

#[cfg(unix)]
#[test]
fn failed_lua_commands_do_not_log_dotenv_values() {
    let dir = TempDir::new("dotenv-log");
    dir.write(".env", "BK_DOT_VALUE=private-value");
    dir.write(
        "baursak.lua",
        r#"
task("argv", function(v) sh({"false", v.BK_DOT_VALUE}) end)
task("shell", function() sh("false " .. os.getenv("BK_DOT_VALUE")) end)
"#,
    );
    for task in ["argv", "shell"] {
        let out = invoke(&dir, &[task]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("non-zero exit code"));
        assert!(!stderr(&out).contains("private-value"));
        assert!(!stdout(&out).contains("private-value"));
    }
}
