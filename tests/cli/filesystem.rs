use super::*;

fn invoke(dir: &TempDir, script: &str) -> String {
    dir.write("baursak.lua", script);
    let out = Command::new(env!("CARGO_BIN_EXE_bk"))
        .current_dir(dir.path())
        .env("BK_FS_BIN", env!("CARGO_BIN_EXE_bk"))
        .arg("test")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    stdout(&out)
}

#[test]
fn immutable_paths_and_task_relative_io() {
    let dir = TempDir::new("paths");
    dir.write("work/file", "test");
    invoke(
        &dir,
        r#"
local root = fs.cwd()
local assets = fs.path("assets")
local sprite = assets / "sprites" / fs.path("hero.big.aseprite")
assert(sprite.name == "hero.big.aseprite")
assert(sprite.extension == ".aseprite" and sprite.stem == "hero.big")
assert(sprite.parent == fs.path("assets/sprites"))
assert(assets.parent == fs.path("."))
assert(table.concat(sprite.parts, ",") == "assets,sprites,hero.big.aseprite")
assert(sprite:with_extension(".png") == sprite:with_name("hero.big.png"))
assert(sprite:with_extension("png").extension == ".png")
assert(sprite:with_extension("").name == "hero.big")
assert(fs.path(".env").extension == "")
assert(sprite:relative_to(".") == sprite)
assert(sprite:relative_to(assets) == fs.path("sprites/hero.big.aseprite"))
assert(not pcall(sprite.relative_to, sprite, "other"))
assert(not pcall(sprite.with_name, sprite, "bad\0name"))
assert(not pcall(sprite.with_extension, sprite, "bad/path"))
assert(not pcall(function() sprite.name = "oops" end))
assert(fs.path(tostring(sprite)) == sprite)
assert(not sprite:is_absolute() and sprite:absolute() == root / sprite)

task("test", {
    working_dir = "work",
    run = function()
        assert(fs.cwd() == root / "work")
        assert(assets:absolute() == root / "work" / assets)
        assert(fs.path("file"):resolve():read() == "test")
        sprite.parent:mkdir({ parents = true })
        fs.mkdir(sprite.parent, { exist_ok = true })
        assert(not pcall(fs.mkdir, sprite.parent))
        assert(fs.is_dir(assets) and sprite.parent:is_dir())
        sprite:write("a\0\255")
        fs.append(sprite, "bc")
        sprite:touch()
        assert(fs.read(sprite) == "a\0\255bc")
        local info = sprite:stat()
        assert(info.size == 5 and info.is_file and not info.is_dir and info.modified > 0)
        fs.touch("empty")
        assert(fs.stat("empty").size == 0)
    end,
})
"#,
    );
    assert!(!dir.path().join("assets").exists());
    assert_eq!(
        fs::read(dir.path().join("work/assets/sprites/hero.big.aseprite")).unwrap(),
        b"a\0\xffbc"
    );
}

#[test]
fn sorted_traversal_and_exclusions() {
    let dir = TempDir::new("traversal");
    for name in [
        "sprites/b.png",
        "logo.png",
        "sprites/a.png",
        "drafts/z.png",
        "music.wav",
    ] {
        dir.write(&format!("assets/{name}"), "data");
    }
    invoke(
        &dir,
        r#"
task("test", function()
    local assets = fs.path("assets")
    local function names(iterator)
        local result = {}
        for p in iterator do
            assert(p:exists())
            table.insert(result, p.name)
        end
        return table.concat(result, ",")
    end
    assert(names(assets:list()) == "drafts,logo.png,music.wav,sprites")
    assert(names(fs.walk(assets)) == "drafts,z.png,logo.png,music.wav,sprites,a.png,b.png")
    assert(names(fs.list("assets")) == names(assets:list()))
    assert(names(assets:walk()) == names(fs.walk("assets")))
    assert(names(assets:glob("*.png")) == "logo.png")
    assert(names(fs.glob("assets/*.png")) == "logo.png")
    assert(names(fs.glob(assets / "*.png")) == "logo.png")
    assert(names(fs.glob({assets / "**/*.png", "!assets/drafts/**"})) == "logo.png,a.png,b.png")
    assert(not pcall(fs.glob, { "*.png", [3] = "gap" }))
    assert(names(assets:glob({"**/*.png", "!drafts/**"})) == "logo.png,a.png,b.png")
    assert(names(fs.glob({"assets/**/*.png", "!assets/drafts/**"})) == "logo.png,a.png,b.png")
    for p in fs.glob("assets/sprites/**") do
        assert(p.parent == assets / "sprites")
    end
    assert(names(assets:glob("*.missing")) == "")
    assert(not pcall(fs.glob, {"!**"}))
    assert(not pcall(fs.glob, "../**"))
end)
"#,
    );
}

#[test]
fn copy_rename_and_remove_share_both_forms() {
    let dir = TempDir::new("operations");
    dir.write("assets/data", "abc");
    invoke(
        &dir,
        r#"
task("test", function()
    local assets = fs.path("assets")
    local data = assets / "data"
    assert(not pcall(fs.copy, data, "assets/data"))
    assert(not pcall(fs.copy, assets, "out"))
    assert(not pcall(fs.copy, assets, assets / "sub", { recursive = true }))
    assert(not pcall(fs.remove, assets, { recurse = true }))
    assert(not pcall(fs.remove, assets))
    assert(not pcall(fs.remove, fs.cwd(), { recursive = true }))
    assert(data:read() == "abc")
    fs.copy(assets, "out", { recursive = true })
    local copy = fs.path("out/data")
    assert(copy:read() == "abc")
    copy:copy("copy")
    fs.rename("copy", assets / "copy")
    copy:rename("moved")
    assert(not fs.exists(copy) and fs.is_file("moved"))
    assets:remove({ recursive = true })
    fs.remove("out")
    assert(not assets:exists() and not fs.exists("out"))
    assert(not pcall(fs.remove, assets))
    fs.remove(assets, { missing_ok = true })
end)
"#,
    );
    assert_eq!(fs::read(dir.path().join("moved")).unwrap(), b"abc");
}

#[test]
fn paths_in_sh_commands_and_redirection() {
    let dir = TempDir::new("sh-paths");
    dir.write("work/sub dir/input file", "bytes");
    dir.write(
        "work/sub dir/test file.lua",
        r#"
task("child", function() io.write(io.read("a")) end)
"#,
    );
    invoke(
        &dir,
        r#"
task("test", {
    working_dir = "work",
    run = function()
        local sub = fs.path("sub dir")
        local bk = fs.path(os.getenv("BK_FS_BIN"))
        sh({bk, "-f", fs.path("test file.lua"), "child"}, {
            cwd = sub,
            stdin = { file = fs.path("input file") },
            stdout = { file = fs.path("output file") },
        })
        assert((sub / "output file"):read() == "bytes")
    end,
})
"#,
    );
}

#[test]
fn path_upvalues_are_cached_by_value() {
    let dir = TempDir::new("path-cache");
    dir.write("input", "abc");
    let script = r#"
local out = fs.path(fs.read("selected"))
task("test", {
    cache = { inputs = {"input"}, outputs = {"result"} },
    run = function()
        fs.write("result", out.name .. fs.read("input"))
    end,
})
"#;
    dir.write("selected", "a");
    assert!(!invoke(&dir, script).contains("[cached]"));
    assert!(invoke(&dir, script).contains("[cached]"));
    dir.write("selected", "b");
    assert!(!invoke(&dir, script).contains("[cached]"));
    assert_eq!(fs::read(dir.path().join("result")).unwrap(), b"babc");
    assert!(invoke(&dir, script).contains("[cached]"));
}

#[cfg(unix)]
#[test]
fn links_are_not_followed_by_traversal_copy_or_removal() {
    let dir = TempDir::new("links");
    let original = dir.write("outside/keep", "original");
    dir.write("assets/data", "data");
    std::os::unix::fs::symlink("../outside", dir.path().join("assets/link")).unwrap();
    fs::hard_link(&original, dir.path().join("alias")).unwrap();
    invoke(
        &dir,
        r#"
task("test", function()
    local link = fs.path("assets/link")
    assert(fs.is_symlink(link) and link:stat().is_symlink)
    assert(link:resolve() == fs.path("outside"):resolve())
    for p in fs.walk("assets") do assert(p.name ~= "keep") end
    for p in fs.glob("assets/link/**") do error(tostring(p)) end
    assert(not pcall(fs.copy, "outside/keep", "alias"))
    assert(not pcall(fs.copy, "assets", "dest", { recursive = true }))
    link:remove({ recursive = true })
    assert(not link:is_symlink())
end)
"#,
    );
    assert_eq!(fs::read(original).unwrap(), b"original");
}
