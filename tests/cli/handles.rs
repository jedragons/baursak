use super::*;

#[test]
fn concurrent_lua_children_keep_arguments_context_and_messages() {
    let dir = TempDir::new("async-run");

    dir.write("first/.env", "BK_ASYNC=one");
    dir.write("second/.env", "BK_ASYNC=two");
    dir.write(
        "baursak.lua",
        r#"
task("first", {
    cache={inputs={"first/.env"}, outputs={"first/out"}},
    args={"async"}, dotenv="first/.env",
    run=function(args)
        assert(args.async == "named")
        local msg = receive()
        assert(os.getenv("BK_ASYNC") == "one")
        fs.write("first/out", msg)
    end,
})
task("second", {
    dotenv="second/.env",
    run=function()
        assert(os.getenv("BK_ASYNC") == "two")
        fs.write("second/out", "two")
    end,
})
task("parent", {
    args={"message"},
    run=function(args)
        local a = run("first", {async="named"}, {async=true})
        local b = run("second", nil, {async=true})
        b:wait()
        assert(a:is_running())
        a:send(args.message)
    end,
})
"#,
    );
    let out = bk_in(dir.path(), &["parent", "one"]);
    assert!(out.status.success(), "{}", stderr(&out));
    for (path, expected) in [("first/out", "one"), ("second/out", "two")] {
        assert_eq!(fs::read_to_string(dir.path().join(path)).unwrap(), expected);
    }
    let out = bk_in(dir.path(), &["parent", "updated"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(dir.path().join("first/out")).unwrap(),
        "updated"
    );
}

#[test]
#[cfg(unix)]
fn cache_records_children_in_invocation_order() {
    let dir = TempDir::new("async-trace");
    dir.write(
        "baursak.lua",
        r#"
task("slow", function() sh("sleep 0.2") end)
task("fast", function() end)
task("parent", {
    cache={inputs={"baursak.lua"}},
    run=function()
        run("slow", {}, {async=true})
        run("fast")
    end,
})
"#,
    );
    let out = bk_in(dir.path(), &["parent"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let entry = fs::read_dir(dir.path().join(".baursak/cache/v2"))
        .unwrap()
        .flatten()
        .find(|f| f.path().extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let data = fs::read_to_string(entry.path()).unwrap();
    assert!(data.find("slow").unwrap() < data.find("fast").unwrap());
    let out = bk_in(dir.path(), &["parent"]);
    assert!(
        stdout(&out).contains("[cached] parent"),
        "{} {}",
        stdout(&out),
        stderr(&out)
    );
}

#[test]
fn observed_and_unobserved_errors() {
    let dir = TempDir::new("async-errors");
    dir.write(
        "baursak.lua",
        r#"
task("bad", function() error("broken child") end)
task("caught", function()
    local h = run("bad", {}, {async=true})
    assert(not pcall(function() h:wait() end))
end)
task("ignored", function() run("bad", {}, {async=true}) end)
"#,
    );
    let out = bk_in(dir.path(), &["caught"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = bk_in(dir.path(), &["ignored"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("broken child"), "{}", stderr(&out));
}

#[test]
#[cfg(unix)]
fn pipe_restart_early_exit_and_timeout() {
    let dir = TempDir::new("async-pipe");
    dir.write("baursak.lua", r#"
task("main", function()
    local h = sh("read line; printf %s \"$line\"", {async=true, stdin="pipe", capture=true, timeout=3})
    h:send("a")
    h:send("b\n")
    assert(h:wait().stdout == "ab")
    h:restart()
    h:send("c\n")
    assert(h:wait().stdout == "c")

    local child = sh("sleep 0.1; exit 7", {async=true, check=false})
    while child:is_running() do assert(receive() == nil) end
    assert(child:wait().code == 7)
    assert(sh("sleep 10", {async=true, check=false, timeout=0.1}):wait().timed_out)
end)
"#);
    let out = bk_in(dir.path(), &[]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
#[cfg(unix)]
fn stop_cancels_nested_commands() {
    let dir = TempDir::new("async-stop");
    dir.write(
        "baursak.lua",
        r#"
task("worker", function()
    sh([[
        (
            touch ready
            tries=0
            until test -e released || test "$tries" -ge 200; do
                sleep 0.05
                tries=$((tries + 1))
            done
            touch orphan
        ) & wait
    ]], {async=true})
end)
task("main", function()
    local child = run("worker", {}, {async=true})
    sh("until test -e ready; do sleep 0.01; done", {timeout=3})
    assert(child:is_running())
    child:stop()
    fs.touch("released")
    assert(not child:is_running())
end)
"#,
    );

    // bk_in drains inherited stdout and stderr until EOF, so a surviving
    // descendant would finish its write before we check for the file.
    let out = bk_in(dir.path(), &["main"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!dir.path().join("orphan").exists());
}

#[test]
#[cfg(unix)]
fn interrupt_stops_async_process_groups_without_watch() {
    let dir = TempDir::new("async-interrupt");
    dir.write(
        "baursak.lua",
        r#"
task("main", function()
    sh("touch ready; (sleep 1; touch orphan) & wait", {async=true})
end)
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if dir.path().join("ready").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(dir.path().join("ready").exists());
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(!child.wait().unwrap().success());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(!dir.path().join("orphan").exists());
}
