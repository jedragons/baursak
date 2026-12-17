use super::*;
use std::{
    process::Child,
    thread::sleep,
    time::{Duration, Instant},
};

struct Watcher(Child);

impl Watcher {
    fn start(dir: &TempDir, args: &[&str]) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_bk"))
                .current_dir(dir.path())
                .arg("-w")
                .args(args)
                .stderr(fs::File::create(dir.path().join("log")).unwrap())
                .spawn()
                .unwrap(),
        )
    }

    fn wait_for(&mut self, dir: &TempDir, file: &str, text: &str) {
        let start = Instant::now();
        loop {
            let contents = fs::read_to_string(dir.path().join(file))
                .unwrap_or_default()
                .replace("\r\n", "\n");
            if contents.contains(text) {
                return;
            }
            if self.0.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(15) {
                let log = fs::read_to_string(dir.path().join("log")).unwrap();
                panic!("waiting for {text:?} in {file}, got {contents:?}\n{log}");
            }
            sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn explicit_changes_reach_cached_nested_tasks_and_outputs_do_not_loop() {
    let dir = TempDir::new("watch-cache");
    dir.write("input", "first");
    dir.write("tools/a", "v1");
    dir.write(
        "baursak.lua",
        r#"
task("child", {
    watch = { "tools/**", "!tools/ignore", "output" },
    cache = { inputs = { "input" }, outputs = { "output" } },
    run = function()
        local log = assert(io.open("runs", "a"))
        log:write("x")
        log:close()
        assert(io.open("output", "w")):close()
    end,
})
task("parent", {
    cache = { inputs = { "baursak.lua" } },
    run = function() run("child") end,
})
"#,
    );
    assert!(bk_in(dir.path(), &["parent"]).status.success());
    let mut watch = Watcher::start(&dir, &["parent"]);
    watch.wait_for(&dir, "log", "Watching");
    dir.write("tools/ignore", "excluded");
    sleep(Duration::from_millis(450));
    assert_eq!(fs::read_to_string(dir.path().join("runs")).unwrap(), "x");
    dir.write("tools/a", "version 2");
    watch.wait_for(&dir, "runs", "xx");
    sleep(Duration::from_millis(600));
    assert_eq!(fs::read_to_string(dir.path().join("runs")).unwrap(), "xx");
    fs::remove_file(dir.path().join("output")).unwrap();
    watch.wait_for(&dir, "runs", "xxx");
    dir.write("input", "second");
    watch.wait_for(&dir, "runs", "xxxx");
}

#[test]
fn reloads_modules_dotenv_and_taskfile_after_syntax_error() {
    let dir = TempDir::new("watch-reload");
    dir.write("helper.lua", "return 'A'");
    dir.write(".env.dev", "BK_WATCH_TEST=1");
    let script = r#"
task("dev", {
    args = { "target" },
    dotenv = ".env.dev",
    run = function(args)
        local file = assert(io.open("runs", "a"))
        file:write(args.target, require("helper"), os.getenv("BK_WATCH_TEST"))
        file:close()
    end,
})
"#;
    dir.write("baursak.lua", script);
    let mut watch = Watcher::start(&dir, &["dev", "game"]);
    watch.wait_for(&dir, "runs", "gameA1");
    dir.write("helper.lua", "return 'BC'");
    watch.wait_for(&dir, "runs", "gameBC1");
    dir.write(".env.dev", "BK_WATCH_TEST=20");
    watch.wait_for(&dir, "runs", "gameBC20");
    dir.write("baursak.lua", "task(");
    watch.wait_for(&dir, "log", "syntax error");
    dir.write("baursak.lua", &script.replace("args.target", "'fixed'"));
    watch.wait_for(&dir, "runs", "fixedBC20");
}

#[test]
fn restart_exit_code_is_opt_in_and_only_applies_in_watch_mode() {
    let dir = TempDir::new("watch-exit");
    dir.write(
        "baursak.lua",
        r#"
task("play", {
    run = "echo game >> runs; exit 42",
    watch = { restart_on_exit = 42 },
})
"#,
    );
    let output = bk_in(dir.path(), &["play"]);
    assert!(!output.status.success());
    let mut watch = Watcher::start(&dir, &["play"]);
    watch.wait_for(&dir, "log", "Restart requested");
    watch.wait_for(&dir, "runs", "game\ngame\ngame");
}

#[test]
fn shared_dependency_watches_dynamic_children_for_each_parent_and_each_pass() {
    let dir = TempDir::new("watch-shared");
    dir.write("input", "first");
    dir.write(
        "baursak.lua",
        r#"
task("child", {watch = {"input"}, run = function()
    assert(io.open("runs", "a")):write("x"):close()
end})
task("shared", function() run("child") end)

for _, name in ipairs({"game", "editor"}) do
    task(name, {
        depends = {"shared"},
        cache = {inputs = {"baursak.lua"}},
        run = function() assert(io.open(name, "a")):write("x"):close() end,
    })
end
task("all", {depends = {"game", "editor"}})
"#,
    );

    let mut watch = Watcher::start(&dir, &["all"]);
    watch.wait_for(&dir, "log", "Watching");
    assert_eq!(fs::read_to_string(dir.path().join("runs")).unwrap(), "x");

    dir.write("input", "updated");
    watch.wait_for(&dir, "game", "xx");
    watch.wait_for(&dir, "editor", "xx");
    assert_eq!(fs::read_to_string(dir.path().join("runs")).unwrap(), "xx");
}

#[test]
fn invalid_watch_settings_are_rejected_on_load() {
    let dir = TempDir::new("watch-invalid");
    for config in [
        "true",
        "{ '../bad' }",
        "{ 'src/**', force_restart = true }",
        "{ unknown = true }",
        "{ patterns = { 'src/**', bad = true } }",
        "{ restart_on_exit = '42' }",
        "{ patterns = { '!only-exclusion' } }",
    ] {
        dir.write(
            "baursak.lua",
            &format!("task('test', {{ run = 'echo test', watch = {config} }})"),
        );
        let output = bk_in(dir.path(), &["--list"]);
        assert!(
            stderr(&output).contains("invalid watch"),
            "{config}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn watches_a_new_directory_under_the_taskfile_root() {
    let dir = TempDir::new("watch-new-directory");
    dir.write("app/placeholder", "");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    watch = { patterns = { fs.path("app/src") / "**/*.lua" } },
    run = function()
        local log = assert(io.open("runs", "a"))
        log:write("x")
        log:close()
    end,
})
task("dev", { depends = { "build" } })
"#,
    );
    let mut watch = Watcher::start(&dir, &["dev"]);
    watch.wait_for(&dir, "log", "Watching");
    fs::create_dir(dir.path().join("app/src")).unwrap();
    sleep(Duration::from_millis(450));
    dir.write("app/src/sprite.lua", "return 42");
    watch.wait_for(&dir, "runs", "xx");
}

#[cfg(unix)]
#[test]
fn cancelling_a_lua_task_stops_its_captured_command() {
    let dir = TempDir::new("watch-sh");
    dir.write(
        "baursak.lua",
        r#"
task("child", function()
    sh("sh play.sh", { stdout = "capture", stderr = "stdout", timeout = 15 })
end)
task("play", { watch = { "trigger" }, run = function() run("child") end })
"#,
    );
    dir.write(
        "play.sh",
        r#"
if test -f started; then
    echo restarted > runs
    exit 0
fi
echo ready > started
for i in $(seq 1 200); do
    test -f release && break
    sleep 0.05
done
echo stale >> runs
"#,
    );

    let mut watch = Watcher::start(&dir, &["play"]);
    watch.wait_for(&dir, "started", "ready");
    dir.write("trigger", "restart");
    watch.wait_for(&dir, "runs", "restarted");
    dir.write("release", "");
    sleep(Duration::from_millis(350));
    assert_eq!(
        fs::read_to_string(dir.path().join("runs")).unwrap(),
        "restarted\n"
    );
}

#[cfg(unix)]
#[test]
fn busy_tasks_restart_or_queue_one_execution() {
    for force in [true, false] {
        let dir = TempDir::new("watch-busy");
        dir.write(
            "baursak.lua",
            &format!(
                r#"
task("play", {{
    watch = {{ patterns = {{ "trigger" }}, force_restart = {force} }},
    run = "sh play.sh",
}})
"#
            ),
        );
        dir.write(
            "play.sh",
            r#"
if test -f started; then
    printf restarted >> runs
    exit 0
fi
echo ready > started
for i in $(seq 1 200); do
    test -f release && break
    sleep 0.05
done
printf finished >> runs
"#,
        );
        let mut watch = Watcher::start(&dir, &["play"]);
        watch.wait_for(&dir, "started", "ready");
        dir.write("trigger", "first");
        dir.write("trigger", "second");
        if !force {
            sleep(Duration::from_millis(500));
            dir.write("release", "");
        }
        watch.wait_for(&dir, "runs", "restarted");
        dir.write("release", "");
        sleep(Duration::from_millis(350));
        let expected = if force {
            "restarted"
        } else {
            "finishedrestarted"
        };
        assert_eq!(
            fs::read_to_string(dir.path().join("runs")).unwrap(),
            expected
        );
    }
}

#[test]
fn diagnostics_include_watch_restarts() {
    let dir = TempDir::new("watch-diagnostics");
    dir.write(
        "baursak.lua",
        r#"
task("dev", {
    watch = { "trigger" },
    cache = { inputs = { "baursak.lua" } },
    run = function() end,
})
"#,
    );

    let mut watch = Watcher::start(&dir, &["--explain", "--timings", "dev"]);
    watch.wait_for(&dir, "log", "Watching");
    watch.wait_for(&dir, "log", "[timing] dev:");
    dir.write("trigger", "go");
    watch.wait_for(&dir, "log", "[cache] dev: miss (watch restart)");
}

#[test]
fn watches_nested_depfile_inputs_on_hits_and_after_rebuilds() {
    let dir = TempDir::new("watch-depfile");
    dir.write("header", "one");
    dir.write(
        "baursak.lua",
        r#"
task("child", {
    cache = { depfile = "child.d" },
    run = function()
        fs.append("runs", "x")
        fs.write("child.d", "child: header")
    end,
})
task("parent", {
    cache = { inputs = {"baursak.lua"} },
    run = function() run("child") end,
})
"#,
    );
    assert!(bk_in(dir.path(), &["parent"]).status.success());
    let mut watch = Watcher::start(&dir, &["parent"]);
    watch.wait_for(&dir, "log", "Watching");
    dir.write("header", "second");
    watch.wait_for(&dir, "runs", "xx");
    sleep(Duration::from_millis(350));
    dir.write("header", "third");
    watch.wait_for(&dir, "runs", "xxx");
}

#[test]
fn rejects_reload_with_explicit_force_restart() {
    let dir = TempDir::new("reload-config");
    dir.write(
        "baursak.lua",
        r#"
task("serve", {watch={on_reload=function() end, force_restart=false}})
"#,
    );
    let output = bk_in(dir.path(), &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("on_reload and force_restart"));
}

#[test]
fn reload_keeps_lua_root_alive_and_compares_successful_outputs() {
    let dir = TempDir::new("reload-lua");
    dir.write("source", "one");
    let script = r#"
task("assets", {
    aliases={"alias"},
    cache={inputs={"source"}, outputs={"asset"}},
    run=function()
        local value = fs.read("source")
        if value == "broken" then error("bad build") end
        fs.write("asset", value:sub(1,3))
    end,
})
task("always", function() end)
task("dev", {
    depends={"alias", "always"},
    watch={on_reload=function(h, changed)
        assert(changed.always and not changed.alias)
        if changed.assets then h:send("reload") else h:send("same") end
    end},
    run=function()
        fs.append("runs", "start ")
        while true do fs.append("runs", receive() .. " ") end
    end,
})
"#;
    dir.write("baursak.lua", script);
    let mut watch = Watcher::start(&dir, &["dev"]);
    watch.wait_for(&dir, "runs", "start ");
    dir.write("source", "one again");
    watch.wait_for(&dir, "runs", "start same ");
    dir.write("source", "broken");
    watch.wait_for(&dir, "log", "bad build");
    dir.write("source", "two");
    watch.wait_for(&dir, "runs", "start same reload ");
    dir.write("baursak.lua", &script.replace("\"same\"", "\"latest\""));
    watch.wait_for(&dir, "runs", "start same reload latest ");
    dir.write("baursak.lua", &script.replace("\"start \"", "\"new \""));
    watch.wait_for(&dir, "runs", "latest new same ");
}

#[cfg(unix)]
#[test]
fn reload_controls_shell_stdin_and_restarts() {
    let dir = TempDir::new("reload-shell");
    dir.write("code", "one");
    dir.write("asset", "a");
    dir.write(
        "baursak.lua",
        r#"
task("game", {cache={inputs={"code"}, outputs={"bin"}}, run="cp code bin"})
task("dev", {
    depends={"game"},
    watch={patterns={"asset"}, on_reload=function(h, changed)
        if changed.game then h:restart() else h:send("reload\n") end
    end},
    run="echo start >> runs; cat >> runs",
})
"#,
    );
    let mut watch = Watcher::start(&dir, &["dev"]);
    watch.wait_for(&dir, "runs", "start\n");
    dir.write("asset", "bb");
    watch.wait_for(&dir, "runs", "start\nreload\n");
    dir.write("code", "three");
    watch.wait_for(&dir, "runs", "start\nreload\nstart\n");
    dir.write("asset", "ccc");
    watch.wait_for(&dir, "runs", "reload\nstart\nreload\n");
}

#[test]
#[cfg(unix)]
fn reload_lua_forwards_to_child_and_ctrl_c_cleans_up() {
    let dir = TempDir::new("reload-forward");
    dir.write("input", "a");
    dir.write(
        "baursak.lua",
        r#"
task("dev", {
    watch={patterns={"input"}, on_reload=function(h) h:send("reload\n") end},
    run=function()
        local child = sh("echo start >> runs; cat >> runs; touch orphan", {async=true,stdin="pipe"})
        while child:is_running() do
            local message = receive()
            if message then child:send(message) end
        end
        child:wait()
    end,
})
"#,
    );
    let mut watch = Watcher::start(&dir, &["dev"]);
    watch.wait_for(&dir, "runs", "start\n");
    dir.write("input", "bb");
    watch.wait_for(&dir, "runs", "start\nreload\n");
    assert!(
        Command::new("kill")
            .args(["-INT", &watch.0.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(watch.0.wait().unwrap().success());
    assert!(!dir.path().join("orphan").exists());
}

#[test]
#[cfg(unix)]
fn reload_honors_restart_exit_code() {
    let dir = TempDir::new("reload-exit");
    dir.write(
        "baursak.lua",
        r#"
task("dev", {
    watch={restart_on_exit=42, on_reload=function() end},
    run="if test -f ran; then touch restarted; else touch ran; exit 42; fi",
})
"#,
    );
    let mut watch = Watcher::start(&dir, &[]);
    watch.wait_for(&dir, "log", "Watching for changes");
    assert!(dir.path().join("restarted").exists());
}

#[test]
fn reload_rebuilds_cached_lua_while_cached_child_waits_for_messages() {
    let dir = TempDir::new("reload-lock");
    dir.write("input", "a");
    dir.write(
        "baursak.lua",
        r#"
task("build", {
    cache={inputs={"input"}, outputs={"asset"}},
    run=function() fs.write("asset", fs.read("input")) end,
})
task("worker", {
    cache={inputs={"baursak.lua"}},
    run=function()
        fs.append("runs", "started ")
        fs.append("runs", receive())
    end,
})
task("dev", {
    depends={"build"},
    watch={on_reload=function(h, changed)
        if changed.build then h:send("reload") end
    end},
    run=function()
        local worker = run("worker", nil, {async=true})
        worker:send(receive())
        worker:wait()
    end,
})
"#,
    );
    let mut watch = Watcher::start(&dir, &["dev"]);
    watch.wait_for(&dir, "runs", "started ");
    dir.write("input", "bb");
    watch.wait_for(&dir, "runs", "started reload");
}

#[test]
fn reload_checks_native_build_before_the_explicit_taskfile_from_a_subfolder() {
    let dir = TempDir::new("watch-native");
    dir.write("project/sub/placeholder", "");
    dir.write("project/source", "one");
    dir.write(
        "project/baursak/native/build.lua",
        r#"
return {
    cache = {inputs = {"source"}, outputs = {"built"}},
    run = function() fs.write("built", fs.read("source")) end,
}
"#,
    );
    dir.write(
        "project/baursak/tasks.lua",
        r#"
local built = assert(io.open("built")):read("a")
task("show", function() fs.append("runs", built) end)
"#,
    );
    let mut watch = Watcher::start(
        &dir,
        &["-d", "project/sub", "-f", "../baursak/tasks.lua", "show"],
    );
    watch.wait_for(&dir, "project/runs", "one");
    dir.write("project/source", "two!");
    watch.wait_for(&dir, "project/runs", "onetwo!");
}
