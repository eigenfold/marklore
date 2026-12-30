use std::env;
use std::path::PathBuf;

#[path = "../marklore-gate/build.rs"]
#[expect(dead_code, reason = "the gate's build runs its `main`; this build calls the parts it is made of")]
mod winres;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../marklore-gate/build.rs");
    println!("cargo:rerun-if-changed=../marklore-gate/assets/marklore.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("../marklore-gate/assets/marklore.ico");
    let ico_bytes = std::fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));

    let version_str = env!("CARGO_PKG_VERSION");
    let (major, minor, patch, build) = winres::parse_semver(version_str);
    let version = winres::VersionInfo {
        major,
        minor,
        patch,
        build,
        version_str,
        product_name: "Marklore",
        file_description: "Marklore AI connection",
        internal_name: "marklore-mcp",
        original_filename: "marklore-mcp.exe",
    };

    let res_bytes = winres::build_res(&ico_bytes, &version).expect("failed to build Windows .res");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("marklore-mcp.res");
    std::fs::write(&res_path, &res_bytes)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", res_path.display()));

    println!("cargo:rustc-link-arg-bin=marklore-mcp={}", res_path.display());
}
