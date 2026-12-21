use std::{env, fs, time::Duration};

use baursak::Runner;
use tempfile::tempdir;
use tokio::time::{sleep, timeout};

// Each test observes the process directory outside Runner's own lock.
static HOST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn library_runs_real_tasks_and_restores_the_host() {
    let _host = HOST.lock().await;
    let original = env::current_dir().unwrap();
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join(".env"), "BK_EMBED_VALUE=local").unwrap();
    fs::write(
        root.join("baursak.lua"),
        r#"
        task("_private", function() fs.touch("dependency") end)
        --- Build a game
        task("build", {
            args = {"name"}, aliases = {"b"}, depends = {"_private"},
            run = function(args)
                fs.write("built", args.name .. os.getenv("BK_EMBED_VALUE"))
            end,
        })
        task("fail", function() error("bad task") end)
        task("exit", function() os.exit(42) end)
    "#,
    )
    .unwrap();

    let runner = Runner::new(root.join("sub"));
    let tasks = runner.tasks().await.unwrap();
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].name, "build");
    assert_eq!(tasks[0].aliases, ["b"]);
    assert_eq!(tasks[0].description.as_deref(), Some("Build a game"));
    assert_eq!(env::current_dir().unwrap(), original);

    runner.run("b", &["--version"]).await.unwrap();
    assert!(root.join("dependency").exists());
    assert_eq!(
        fs::read_to_string(root.join("built")).unwrap(),
        "--versionlocal"
    );
    runner.run_default(&["demo"]).await.unwrap();
    assert_eq!(fs::read_to_string(root.join("built")).unwrap(), "demolocal");

    for (name, reason) in [
        ("fail", "bad task"),
        ("exit", "os.exit"),
        ("_private", "private"),
    ] {
        let message = runner.run(name, &[]).await.unwrap_err().to_string();
        assert!(message.contains(reason), "{message}");
        assert_eq!(env::current_dir().unwrap(), original);
    }

    fs::write(root.join("custom.lua"), "task('custom', 'echo ok')").unwrap();
    runner
        .taskfile("../custom.lua")
        .run("custom", &[])
        .await
        .unwrap();
    assert_eq!(env::current_dir().unwrap(), original);
}

#[tokio::test]
async fn cancellation_restores_directory_and_unblocks_the_next_runner() {
    let _host = HOST.lock().await;
    let original = env::current_dir().unwrap();
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    fs::write(
        first.path().join("baursak.lua"),
        r#"
        task("loop", function()
            fs.touch("ready")
            while true do end
        end)
    "#,
    )
    .unwrap();
    fs::write(
        second.path().join("baursak.lua"),
        "task('next', function() fs.touch('done') end)",
    )
    .unwrap();

    let runner = Runner::new(second.path());
    {
        let marker = first.path().join("ready");
        let first = Runner::new(first.path());
        let mut running = std::pin::pin!(first.run("loop", &[]));
        let ready = async {
            while !marker.exists() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            result = &mut running => panic!("task ended early: {result:?}"),
            result = timeout(Duration::from_secs(5), ready) => result.unwrap(),
        }

        assert!(
            timeout(Duration::from_millis(50), runner.run("next", &[]))
                .await
                .is_err()
        );
        assert!(!second.path().join("done").exists());
    }

    assert_eq!(env::current_dir().unwrap(), original);
    runner.run("next", &[]).await.unwrap();
    assert!(second.path().join("done").exists());
    assert_eq!(env::current_dir().unwrap(), original);
}

#[tokio::test]
async fn workspace_dispatch_never_reexecutes_the_host() {
    let _host = HOST.lock().await;
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("baursak")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    let marker = root.join("baursak/workspace.lua");
    fs::write(&marker, "os.exit(42)").unwrap();
    let runner = Runner::new(root);
    assert!(
        runner
            .tasks()
            .await
            .unwrap_err()
            .to_string()
            .contains("os.exit")
    );

    fs::write(&marker, "return {members={'app'}}").unwrap();
    fs::write(
        root.join("baursak.lua"),
        "task('all', {depends={'//app:build'}})",
    )
    .unwrap();
    fs::write(
        root.join("app/baursak.lua"),
        "task('build', function() fs.touch('done') end)",
    )
    .unwrap();

    let error = runner.run("all", &[]).await.unwrap_err().to_string();
    assert!(error.contains("workspace_binary"), "{error}");
    runner.run("//app:build", &[]).await.unwrap();
    fs::remove_file(root.join("app/done")).unwrap();

    runner
        .workspace_binary(env!("CARGO_BIN_EXE_bk"))
        .run("all", &[])
        .await
        .unwrap();
    assert!(root.join("app/done").exists());
}

#[tokio::test]
async fn separate_calls_share_the_disk_cache_and_support_forced_runs() {
    let _host = HOST.lock().await;
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("input"), "v1").unwrap();
    fs::write(
        root.join("baursak.lua"),
        r#"
        task("build", {
            cache = { inputs = {"input"}, outputs = {"out"} },
            run = function()
                local f = assert(io.open("calls", "a"))
                f:write("x")
                f:close()
                fs.write("out", fs.read("input"))
            end,
        })
    "#,
    )
    .unwrap();

    let runner = Runner::new(root);
    runner.run("build", &[]).await.unwrap();
    runner.run("build", &[]).await.unwrap();
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "x");

    runner.rerun(true).run("build", &[]).await.unwrap();
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "xx");
}

#[tokio::test]
async fn workspace_evaluation_can_be_cancelled() {
    let _host = HOST.lock().await;
    let original = env::current_dir().unwrap();
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("baursak")).unwrap();
    let config = dir.path().join("baursak/workspace.lua");
    // Bound the loop so a regression fails the test instead of hanging it.
    fs::write(
        &config,
        r#"
        local deadline = os.clock() + 0.5
        while os.clock() < deadline do end
        error("workspace blocked the runtime")
        "#,
    )
    .unwrap();
    let runner = Runner::new(dir.path());
    assert!(
        timeout(Duration::from_millis(50), runner.tasks())
            .await
            .is_err()
    );
    assert_eq!(env::current_dir().unwrap(), original);

    fs::write(config, "return {members={}}").unwrap();
    fs::write(dir.path().join("baursak.lua"), "task('ok', 'echo ok')").unwrap();
    assert_eq!(runner.tasks().await.unwrap()[0].name, "ok");
}
