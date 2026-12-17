use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let include = PathBuf::from(env::var_os("DEP_LUA_INCLUDE").unwrap());
    println!("cargo:rustc-env=LUA_INCLUDE={}", include.display());

    // Modules resolve their Lua API calls against the VM embedded in bk.
    match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "macos" => println!("cargo:rustc-link-arg-bin=bk=-Wl,-export_dynamic"),
        "windows" => {
            // Derive the export list from the exact headers used by mlua.
            let mut exports = String::from("EXPORTS\n");
            for header in ["lua.h", "lauxlib.h", "lualib.h"] {
                let contents = fs::read_to_string(include.join(header)).unwrap();
                for line in contents.lines() {
                    if matches!(
                        line.split_whitespace().next(),
                        Some("LUA_API" | "LUALIB_API" | "LUAMOD_API")
                    ) {
                        let (_, rest) = line.split_once('(').unwrap();
                        let (symbol, _) = rest.split_once(')').unwrap();
                        exports.push_str(symbol);
                        exports.push('\n');
                    }
                }
            }

            let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("lua.def");
            fs::write(&path, exports).unwrap();
            let prefix = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
                "/DEF:"
            } else {
                ""
            };
            println!("cargo:rustc-link-arg-bin=bk={prefix}{}", path.display());
        }
        _ => println!("cargo:rustc-link-arg-bin=bk=-Wl,--export-dynamic"),
    }
}
