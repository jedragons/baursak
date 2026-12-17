use super::*;

fn invoke(dir: &TempDir) -> String {
    let output = bk_in(dir.path(), &["test"]);
    assert!(output.status.success(), "{}", stderr(&output));
    stdout(&output)
}

#[test]
fn round_trip_manifest_and_empty_containers() {
    let dir = TempDir::new("json-manifest");
    dir.write(
        "baursak.lua",
        r#"
local manifest = json.decode('{"name":"英雄","ids":[1,null,3],"music":null,"debug":false}')
task("test", function()
    assert(manifest.name == "英雄" and manifest.debug == false)
    assert(#manifest.ids == 3 and manifest.ids[2] == json.null)
    assert(manifest.music == json.null and manifest.missing == nil)
    assert(json.decode("null") == json.null and json.encode(nil) == "null")
    assert(json.decode(json.encode("a\0\nb")) == "a\0\nb")
    assert(json.decode(json.encode(math.maxinteger)) == math.maxinteger)
    local fraction = 0.11663194269285193
    assert(json.decode(json.encode(fraction)) == fraction)

    local frames = json.array()
    assert(json.encode({ frames, {}, json.null }) == '[[],{},null]')
    frames[1] = 2.5
    assert(json.encode(frames) == "[2.5]")
    assert(json.encode(json.array()) == "[]")

    manifest.ids[1], manifest.ids[2], manifest.ids[3] = nil, nil, nil
    manifest.extra = json.decode("{}")
    local compact = json.encode(manifest)
    assert(compact == '{"debug":false,"extra":{},"ids":[],"music":null,"name":"英雄"}')

    local pretty = json.encode(manifest, { pretty = true })
    assert(pretty:find('\n  "debug": false'))
    assert(json.encode(json.decode(pretty)) == compact)
end)
"#,
    );
    invoke(&dir);
}

#[test]
fn invalid_json_and_lossy_conversions_raise_lua_errors() {
    let dir = TempDir::new("json-errors");
    dir.write(
        "baursak.lua",
        r#"
task("test", function()
    local ok, err = pcall(json.decode, "[1,]")
    assert(not ok and tostring(err):find("line 1 column"))
    assert(not pcall(json.decode, "true false"))
    assert(not pcall(json.decode, 123))
    assert(not pcall(json.decode, "[9223372036854775808]"))
    assert(not pcall(json.encode, {}, { prettty = true }))
    assert(not pcall(json.encode, {}, { pretty = 1 }))
    assert(not pcall(json.array, {1, 2}))

    local cyclic = {}
    cyclic.child = { cyclic }
    local mixed = json.decode("[1]")
    mixed.other = true
    local deep = {}
    for i = 1, 150 do deep = {deep} end

    for _, value in ipairs({
        cyclic, mixed, deep, {1, label = "bad"}, {[1] = 1, [3] = 3},
        {[0] = 1}, {[true] = 1}, {["\255"] = 1}, "\255",
        math.huge, 0/0, fs.path("bad"), {fn = function() end},
    }) do
        assert(not pcall(json.encode, value), tostring(value))
    end

    local shared = {1}
    assert(json.encode({shared, shared}) == "[[1],[1]]")
end)
"#,
    );
    invoke(&dir);
}

#[test]
fn async_json_preserves_the_nesting_limit() {
    let dir = TempDir::new("json-depth");
    dir.write(
        "baursak.lua",
        r#"
task("child", function()
    for _, wrap in ipairs({
        function(v) return {v} end,
        function(v) return {field = v} end,
    }) do
        local value = 1
        for i = 1, 127 do value = wrap(value) end

        local encoded = json.encode(value)
        assert(json.encode(json.decode(encoded)) == encoded)

        local ok, err = pcall(json.encode, wrap(value))
        assert(not ok and tostring(err):find("nesting limit exceeded"))
    end
end)

task("test", function()
    run("child", {}, {async = true}):wait()
end)
"#,
    );
    invoke(&dir);
}

#[test]
fn captured_json_preserves_cache_hits_and_container_identity() {
    let dir = TempDir::new("json-cache");
    dir.write("input", "unchanged");
    dir.write(
        "baursak.lua",
        r#"
local manifest = json.decode(fs.read("manifest"))
task("test", {
    cache = { inputs = {"input"}, outputs = {"result"} },
    run = function()
        fs.write("result", json.encode(manifest))
    end,
})
"#,
    );

    for text in [r#"{"frames":[null,[]]}"#, r#"{"frames":[null,{}]}"#] {
        dir.write("manifest", text);
        assert!(!invoke(&dir).contains("[cached]"));
        assert_eq!(fs::read_to_string(dir.path().join("result")).unwrap(), text);
        assert!(invoke(&dir).contains("[cached] test"));
    }
}
