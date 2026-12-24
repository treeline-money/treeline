//! DuckDB uses Windows' Restart Manager to report which program has a database
//! locked, but its Rust crate doesn't ask for that library. The CLI and desktop
//! app happen to get it through other dependencies; core's own tests don't.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo:rustc-link-lib=rstrtmgr");
        println!("cargo:rustc-link-arg-tests=rstrtmgr.lib");
    }
}
