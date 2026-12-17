use super::*;

#[test]
fn task_registration_leaves_the_callers_table_intact() {
    let dir = TempDir::new("shared-definition");
    dir.write(
        "baursak.lua",
        r#"
local function build() print("built") end
local opts = { run = build, aliases = { "first" } }

task("one", opts)
assert(opts.run == build and opts.aliases[1] == "first")

opts.aliases = { "second" }
task("two", opts)

local inherited = setmetatable({}, { __index = { run = build } })
task("three", inherited)
assert(rawget(inherited, "run") == nil)

task("both", function()
    run("first")
    run("second")
    run("three")
end)
"#,
    );
    let out = bk_in(dir.path(), &["both"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        ["built", "built", "built"]
    );
}

#[test]
fn unknown_task_fields_fail_before_any_task_runs() {
    let dir = TempDir::new("unknown-field");
    dir.write(
        "baursak.lua",
        r#"
task("ok", function() fs.touch("ran") end)
task("broken", { rnu = "echo typo" })
"#,
    );

    for arg in ["ok", "--list"] {
        let out = bk_in(dir.path(), &[arg]);
        let error = stderr(&out);
        assert!(!out.status.success());
        assert!(
            error.contains("broken")
                && error.contains("rnu")
                && error.contains("unknown task field"),
            "{error}"
        );
        assert!(!dir.path().join("ran").exists());
    }
}

#[test]
fn mixed_paths_and_strings_respect_each_settings_base_directory() {
    let dir = TempDir::new("path-settings");
    dir.write("env/shared", "BK_PATH_TEST_MODE=shared");
    dir.write("env/local", "BK_PATH_TEST_MODE=local");
    dir.write("work/src/data", "abc");
    dir.write(
        "baursak.lua",
        r#"
local env = fs.path("env")
local source = fs.path("src")
local patterns = { source / "**", "!src/ignored" }

dotenv(env / "shared")
task("shared", {
    watch = patterns,
    run = function() print(os.getenv("BK_PATH_TEST_MODE")) end,
})

task("build", {
    working_dir = fs.path("work"),
    dotenv = env / "local",
    watch = { patterns = patterns, force_restart = false },
    cache = { inputs = patterns, outputs = { fs.path("result") } },
    run = function()
        fs.write("result", os.getenv("BK_PATH_TEST_MODE") .. fs.read(source / "data"))
    end,
})
assert(patterns[1] == source / "**")
"#,
    );

    let run = |task: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_bk"))
            .current_dir(dir.path())
            .env_remove("BK_PATH_TEST_MODE")
            .arg(task)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    };

    let result = dir.path().join("work/result");
    assert_eq!(run("shared").trim(), "shared");
    assert!(!run("build").contains("[cached]"));
    assert_eq!(fs::read_to_string(&result).unwrap(), "localabc");

    dir.write("work/src/ignored", "skip");
    assert!(run("build").contains("[cached]"));

    dir.write("work/src/data", "edited");
    assert!(!run("build").contains("[cached]"));
    assert_eq!(fs::read_to_string(&result).unwrap(), "localedited");
}

#[test]
fn path_globs_keep_the_same_validation_as_strings() {
    let dir = TempDir::new("path-validation");
    for options in [
        "watch = {fs.path('../outside')}",
        "watch = {patterns = {fs.path('src'), [3] = 'gap'}}",
        "cache = {inputs = {fs.path('src'), typo = true}}",
        "cache = {inputs = {fs.path('src')}, outputs = {fs.path('../outside')}}",
    ] {
        dir.write(
            "baursak.lua",
            &format!("task('broken', {{ run = 'echo ok', {options} }})"),
        );
        let out = bk_in(dir.path(), &["--list"]);
        assert!(!out.status.success(), "{options}");
        assert!(stderr(&out).contains("broken"), "{}", stderr(&out));
    }
}
