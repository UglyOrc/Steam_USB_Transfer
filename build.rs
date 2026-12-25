//! Menanam ikon ke dalam exe. `assets/app.res` dibuat dari `assets/app.rc`
//! dengan `rc` atau `llvm-rc`, dan dibaca langsung oleh linker.

fn main() {
    println!("cargo:rerun-if-changed=assets/app.res");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins={root}/assets/app.res");
}
