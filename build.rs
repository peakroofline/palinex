fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(all(windows, feature = "desktop"))]
    {
        println!("cargo:rerun-if-changed=windows.manifest");
        let windows =
            tauri_build::WindowsAttributes::new().app_manifest(include_str!("windows.manifest"));
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
            .expect("prepare the desktop app");
    }
}
