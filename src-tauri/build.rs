fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/desktop.m");
        cc::Build::new()
            .file("src/desktop.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("agent_desktop");
        for framework in ["AppKit", "UserNotifications", "ServiceManagement"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    tauri_build::build();
}
