//! Links the icon, version information and application manifest
//! (`packaging/windows/sshr.rc`) into both Windows executables.
//!
//! Cross builds compile the resources with `llvm-rc`. Without it the build
//! goes on with a warning and the executables have no resources, so compile
//! checks pass; `scripts/package-windows.sh` checks the resources are there.

use std::env;
use std::path::Path;

fn main() {
    // build.rs runs on the build machine: the target comes from Cargo, not cfg!.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
    for file in ["windows/sshr.rc", "windows/sshr.manifest", "icons/Client.ico"] {
        println!("cargo:rerun-if-changed={}", dir.join(file).display());
    }
    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let macros = [format!("VERSION_STR=\"{version}\""), format!("VERSION_NUM={}", version_numbers(&version))];
    let rc = dir.join("windows/sshr.rc");
    match embed_resource::compile(&rc, &macros) {
        embed_resource::CompilationResult::Ok => {}
        embed_resource::CompilationResult::Failed(e) => panic!("compile {}: {e}", rc.display()),
        other => println!("cargo:warning=Windows resources (icon, manifest) not linked: {other}"),
    }
}

/// `1.2.3-beta.1` → `1,2,3,0`, the four numbers VERSIONINFO expects.
fn version_numbers(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts: Vec<u16> = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",")
}
