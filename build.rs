use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RAMULATOR_PREFIX");
    println!("cargo:rerun-if-changed=cpp/ramulator_bridge.h");
    println!("cargo:rerun-if-changed=cpp/ramulator_bridge.cc");

    let prefix = env::var("RAMULATOR_PREFIX").unwrap_or_else(|_| {
        panic!("RAMULATOR_PREFIX is not set; build inside devenv shell with the locked Ramulator 2.1 package")
    });
    let prefix_dir = PathBuf::from(&prefix);
    let include_dir = prefix_dir.join("include");
    let lib_dir = prefix_dir.join("lib");
    let identity_path = prefix_dir.join("share/ramulator/identity.json");

    println!("cargo:rerun-if-changed={}", identity_path.display());
    let identity_file = fs::File::open(&identity_path).unwrap_or_else(|err| {
        panic!(
            "failed to read locked Ramulator identity at {}: {err}",
            identity_path.display()
        )
    });
    let identity: serde_json::Value = serde_json::from_reader(identity_file)
        .unwrap_or_else(|err| panic!("invalid {}: {err}", identity_path.display()));
    let locked: serde_json::Value =
        serde_json::from_str(include_str!("configs/ramulator/identity.json")).unwrap();
    if identity != locked {
        panic!(
            "unexpected Ramulator package at {}: expected {locked}, found {identity}",
            prefix_dir.display()
        );
    }
    let commit = identity["commit"]
        .as_str()
        .expect("missing Ramulator commit");
    println!("cargo:rustc-env=RAMULATOR_SOURCE_COMMIT={commit}");

    let config_header = include_dir.join("ramulator/base/config.h");
    if !config_header.is_file() {
        panic!("missing Ramulator header at {}", config_header.display());
    }

    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .opt_level(2)
        .flag("-isystem")
        .flag(&include_dir)
        .include("cpp")
        .file("cpp/ramulator_bridge.cc")
        .warnings(true)
        .extra_warnings(true)
        .flag_if_supported("-Werror")
        .compile("gem5rs_ramulator_bridge");

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=ramulator");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
}
