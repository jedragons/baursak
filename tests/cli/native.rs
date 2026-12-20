use super::*;

fn run(dir: &TempDir, args: &[&str]) -> String {
    let output = bk_in(dir.path(), args);
    assert!(output.status.success(), "{}", stderr(&output));
    stdout(&output)
}

#[test]
fn build_precedes_even_an_unused_module_and_uses_the_task_cache() {
    let dir = TempDir::new("native-cache");
    let build = dir.write(
        "baursak/native/build.lua",
        r#"
local config = require("native.config")
local build = require("tools.build")
return {
    cache = { inputs = {"source"}, outputs = {"built"} },
    run = function() build(config) end,
}
"#,
    );
    dir.write(
        "baursak/tools/build.lua",
        r#"
return function(config)
    fs.append("runs", "x")
    fs.write("built", config .. fs.read("source"))
end
"#,
    );
    dir.write("baursak/native/config.lua", "return 'a'");
    dir.write("source", "1");
    dir.write(
        "baursak.lua",
        r#"
print(fs.read("built"))
task("test", function() end)
"#,
    );
    assert_eq!(run(&dir, &[]).trim(), "a1");
    assert!(run(&dir, &["--definitions"]).contains("[cached] native/build.lua"));
    assert!(run(&dir, &["--list"]).contains("[cached] native/build.lua"));
    assert_eq!(fs::read_to_string(dir.path().join("runs")).unwrap(), "x");
    dir.write("source", "two");
    assert_eq!(run(&dir, &[]).trim(), "atwo");
    dir.write("baursak/native/config.lua", "return 'b'");
    assert_eq!(run(&dir, &[]).trim(), "btwo");
    fs::remove_file(dir.path().join("built")).unwrap();
    assert_eq!(run(&dir, &[]).trim(), "btwo");
    assert_eq!(run(&dir, &["--rerun"]).trim(), "btwo");
    assert_eq!(
        fs::read_to_string(dir.path().join("runs")).unwrap(),
        "xxxxx"
    );

    fs::write(build, "return function() fs.append('built', '!') end").unwrap();
    assert_eq!(run(&dir, &[]).trim(), "btwo!");
    assert_eq!(run(&dir, &[]).trim(), "btwo!!");
}

#[test]
fn invalid_or_failed_build_stops_loading() {
    let dir = TempDir::new("native-fail");
    dir.write(".baursak/tasks.lua", "fs.touch('loaded')");
    for script in [
        "return {{run = 'echo one'}}",
        "return {}, {}",
        "return {}",
        "return {run = function() error('compiler failed') end}",
    ] {
        dir.write(".baursak/native/build.lua", script);
        for flag in ["--list", "--definitions"] {
            let output = bk_in(dir.path(), &[flag]);
            assert!(!output.status.success());
            assert!(stderr(&output).contains("build.lua"), "{}", stderr(&output));
            assert!(!dir.path().join("loaded").exists());
            assert!(!dir.path().join("meta").exists());
        }
    }
}

#[test]
fn selected_taskfile_owns_the_process_directory() {
    let dir = TempDir::new("native-root");
    dir.write("child/deep/marker", "deep");
    dir.write("child/marker", "child");
    dir.write("marker", "parent");
    dir.write(
        "child/baursak.lua",
        r#"
assert(io.open("marker"):read("a") == "child")
task("parent", {private = true})
"#,
    );
    let script = r#"
assert(io.open("marker"):read("a") == "parent")
assert(not pcall(task, "old", {working_dir="child"}))
task("parent", function()
    assert(fs.read("marker") == "parent")
    assert(io.open("temp", "w")):close()
    assert(os.rename("temp", "renamed"))
    assert(os.remove("renamed"))
    assert(os.execute("echo ok > result"))
    local pipe = assert(io.popen("echo from-pipe"))
    assert(pipe:read("l"):find("from%-pipe"))
    assert(pipe:close())
end)
"#;
    dir.write("baursak.lua", script);
    dir.write("custom.lua", script);
    for args in [
        vec!["-d", "child/deep", "parent"],
        vec!["-d", "child", "-f", "../custom.lua", "parent"],
    ] {
        run(&dir, &args);
        fs::remove_file(dir.path().join("result")).unwrap();
    }
}

#[cfg(any(unix, target_env = "msvc"))]
#[test]
fn loads_a_real_lua_module_at_definition_and_execution_time() {
    let dir = TempDir::new("native-c");
    dir.write("sub/marker", "wrong");
    dir.write("marker", "root");
    dir.write(".env", "BK_NATIVE_DOT=from-file");
    dir.write(
        "baursak/native/raylib.c",
        r#"
#include <stdio.h>
#include <stdlib.h>
#include <lua.h>
#include <lauxlib.h>

static int read_marker(lua_State *L) {
    FILE *f = fopen("marker", "r");
    if (!f) return luaL_error(L, "wrong directory");
    int first = fgetc(f);
    fclose(f);
    lua_pushinteger(L, first);
    lua_pushstring(L, getenv("BK_NATIVE_DOT"));
    return 2;
}

static int annotations(lua_State *L) {
    static int calls = 0;
    if (lua_gettop(L) != 0 || ++calls != 1) return luaL_error(L, "unexpected call");
    lua_pushliteral(L, "---@meta\n---@module 'raylib'\n");
    return 1;
}

#ifdef _WIN32
__declspec(dllexport)
#endif
int luaopen_raylib(lua_State *L) {
    const luaL_Reg api[] = {{"read_marker", read_marker}, {NULL, NULL}};
    luaL_newlib(L, api);
    return 1;
}
"#,
    );
    dir.write(
        "baursak/native/config.lua",
        r#"
return "baursak/native/raylib." .. (is_plat("windows") and "dll" or "so")
"#,
    );
    dir.write(
        "baursak/tools/build.lua",
        r#"
return function(output)
    local src, include = "baursak/native/raylib.c", os.getenv("BK_LUA_INCLUDE")
    if is_plat("windows") then
        sh({os.getenv("BK_CL"), "/LD", "/I" .. include, src, "bk.lib", "/Fe:" .. output})
    elseif is_plat("macos") then
        sh({"cc", "-bundle", "-undefined", "dynamic_lookup", "-I", include, src, "-o", output})
    else
        sh({"cc", "-fPIC", "-shared", "-I", include, src, "-o", output})
    end
end
"#,
    );
    let build = dir.write(
        "baursak/native/build.lua",
        r#"
local compile = require("tools.build")
local output = require("native.config")
return {
    cache = {inputs = {"baursak/native/raylib.c"}, outputs = {output}},
    run = function() compile(output) end,
}
"#,
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_bk"));
    command
        .current_dir(dir.path().join("sub"))
        .env_remove("BK_NATIVE_DOT")
        .env("BK_LUA_INCLUDE", env!("LUA_INCLUDE"));

    #[cfg(target_env = "msvc")]
    {
        let arch = std::env::consts::ARCH;
        let machine = if arch == "aarch64" { "arm64" } else { "x64" };
        let status = find_msvc_tools::find(arch, "lib.exe")
            .unwrap()
            .current_dir(dir.path())
            .args([
                concat!("/def:", env!("OUT_DIR"), "/lua.def"),
                "/name:bk.exe",
                "/out:bk.lib",
            ])
            .arg(format!("/machine:{machine}"))
            .status()
            .unwrap();
        assert!(status.success());

        let cl = find_msvc_tools::find(arch, "cl.exe").unwrap();
        command.env("BK_CL", cl.get_program());
        for (key, value) in cl.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
    }

    let mut invoke = || {
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            stdout(&output),
            stderr(&output)
        );
        stdout(&output)
    };

    let definitions = || {
        let output = bk_in(dir.path(), &["--definitions"]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(output.stderr.is_empty(), "{}", stderr(&output));
    };

    let task = r#"
task("run", {
    cache = {inputs = {"marker"}},
    run = function()
        local module = require("raylib")
        assert(module == package.loaded.raylib and module == require("raylib"))
        local first, dot = module.read_marker()
        assert(first == string.byte("r") and dot == nil)
        assert(os.getenv("BK_NATIVE_DOT") == "from-file")
        assert(io.open("marker"):read("a") == fs.read("marker"))
    end,
})
"#;
    dir.write(
        "baursak.lua",
        &format!(
            "local module, path = require('raylib')\nassert(module.read_marker and path)\n{task}"
        ),
    );
    assert!(!invoke().contains("[cached]"));
    let warm = invoke();
    assert!(
        warm.contains("[cached] native/build.lua") && warm.contains("[cached] run"),
        "{warm}"
    );

    let meta = dir.path().join("meta/native/raylib.lua");
    definitions();
    assert!(!meta.exists());

    let source = dir.path().join("baursak/native/raylib.c");
    let changed = fs::read_to_string(&source).unwrap().replace(
        "luaL_newlib(L, api);",
        r#"luaL_newlib(L, api);
    lua_pushcfunction(L, annotations);
    lua_setfield(L, -2, "baursak_meta");"#,
    );
    fs::write(source, changed).unwrap();
    assert!(!invoke().contains("[cached]"));
    assert!(invoke().contains("[cached] run"));
    assert!(!meta.exists());

    dir.write("meta/native/raylib.lua", "old annotations");
    definitions();
    let expected = "---@meta\n---@module 'raylib'\n";
    assert_eq!(fs::read_to_string(&meta).unwrap(), expected);

    let file = fs::File::options().write(true).open(&meta).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    drop(file);
    let modified = fs::metadata(&meta).unwrap().modified().unwrap();
    definitions();
    assert_eq!(fs::metadata(&meta).unwrap().modified().unwrap(), modified);
    fs::remove_file(&meta).unwrap();

    fs::remove_file(build).unwrap();
    fs::rename(
        dir.path().join("baursak/native"),
        dir.path().join(".baursak/native"),
    )
    .unwrap();
    dir.write("baursak.lua", task);
    assert!(!invoke().contains("[cached]"));
    assert!(invoke().contains("[cached] run"));
    assert!(!meta.exists());

    dir.write(
        "baursak/raylib.lua",
        r#"return {
            read_marker = function() print("lua wins") return 114 end,
            baursak_meta = function() return "ordinary Lua" end,
        }"#,
    );
    assert!(invoke().contains("lua wins"));
    assert!(!meta.exists());

    dir.write("baursak.lua", "error('taskfile must not run')");
    // Only the native build can put the module back before discovery.
    let library = if cfg!(windows) {
        "raylib.dll"
    } else {
        "raylib.so"
    };
    fs::rename(
        dir.path().join(".baursak/native").join(library),
        dir.path().join("staged"),
    )
    .unwrap();
    dir.write(
        ".baursak/native/build.lua",
        &format!("return function() fs.rename('staged', '.baursak/native/{library}') end"),
    );
    definitions();
    assert_eq!(fs::read_to_string(&meta).unwrap(), expected);
}
