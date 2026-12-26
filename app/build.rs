//! Windows only: the manifest that lets the app start without a console window.

fn main() {
    println!("cargo:rerun-if-changed=windows.manifest");
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    if is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "msvc") {
        let manifest =
            std::path::absolute("windows.manifest").expect("the folder of the app exists");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
    // Built on Linux, for measurements. The linker of MinGW takes the manifest only as a resource.
    if is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "gnu") {
        let object = std::path::Path::new(&std::env::var("OUT_DIR").expect("cargo sets it"))
            .join("manifest.o");
        let script = object.with_extension("rc");
        std::fs::write(&script, "1 24 \"windows.manifest\"\n").expect("write the resource script");
        let done = std::process::Command::new("x86_64-w64-mingw32-windres")
            .arg("--include-dir=.")
            .arg(&script)
            .arg(&object)
            .status();
        assert!(
            done.is_ok_and(|status| status.success()),
            "windres could not make the manifest"
        );
        println!("cargo:rustc-link-arg-bins={}", object.display());
    }
}
