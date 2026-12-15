use std::env;

fn main() {
    for file in [
        "CMakeLists.txt",
        "patch.cmake",
        "bridge.cpp",
        "windows.cpp",
        "require-interface.patch",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    let mut config = cmake::Config::new(".");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("CARGO_CFG_TARGET_FEATURE")
            .unwrap_or_default()
            .split(',')
            .any(|f| f == "crt-static")
    {
        config
            .static_crt(true)
            .define("static_runtime", "ON")
            .define("CMAKE_MSVC_RUNTIME_LIBRARY", "MultiThreaded");
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") {
        config.define("NAPSTR_STATIC_CXX", "ON");
    }
    let root = config
        .profile("Release")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .build();
    println!("cargo:rustc-link-search=native={}/lib", root.display());
    println!("cargo:rustc-link-lib=static=napstr_rasterbar");
    println!("cargo:rustc-link-lib=static=torrent-rasterbar");
    match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "windows" => {
            if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
                println!("cargo:rustc-link-lib=stdc++");
            }
            for lib in [
                "bcrypt", "crypt32", "mswsock", "ws2_32", "iphlpapi", "advapi32", "userenv",
                "ole32", "rasapi32",
            ] {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        "macos" => {
            for lib in [
                "c++",
                "framework=CoreFoundation",
                "framework=SystemConfiguration",
                "framework=Security",
            ] {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        "linux" if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") => {
            println!("cargo:rustc-link-lib=static=stdc++")
        }
        _ => println!("cargo:rustc-link-lib=stdc++"),
    }
}
