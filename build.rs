#[cfg(feature = "ramulator")]
fn main() {
    println!("cargo:rerun-if-changed=cpp/ramulator_bridge.h");
    println!("cargo:rerun-if-changed=cpp/ramulator_bridge.cc");

    let library = pkg_config::Config::new()
        .range_version("2.1".."3")
        .probe("ramulator")
        .expect("Ramulator 2.1 is required; build inside devenv shell");
    let revision = pkg_config::get_variable("ramulator", "source_revision")
        .expect("Ramulator package must expose source_revision");
    let identity: serde_json::Value =
        serde_json::from_str(include_str!("configs/ramulator/identity.json")).unwrap();
    assert_eq!(
        revision, identity["commit"],
        "unexpected Ramulator revision"
    );
    for package in ["fmt", "yaml-cpp"] {
        let version = identity[package].as_str().expect("missing locked version");
        pkg_config::Config::new()
            .cargo_metadata(false)
            .exactly_version(version)
            .probe(package)
            .unwrap_or_else(|error| panic!("expected {package} {version}: {error}"));
    }
    println!("cargo:rustc-env=RAMULATOR_SOURCE_COMMIT={revision}");

    let mut bridge = cc::Build::new();
    for include_dir in &library.include_paths {
        bridge.flag("-isystem").flag(include_dir);
    }
    bridge
        .cpp(true)
        .std("c++20")
        .opt_level(2)
        .include("cpp")
        .file("cpp/ramulator_bridge.cc")
        .warnings(true)
        .extra_warnings(true)
        .flag_if_supported("-Werror")
        .compile("gem5rs_ramulator_bridge");

    for lib_dir in &library.link_paths {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
    }
}

#[cfg(not(feature = "ramulator"))]
fn main() {}
