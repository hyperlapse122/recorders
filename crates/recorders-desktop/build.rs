//! Compiles the Objective-C part of the macOS Wi-Fi code.

fn main() {
    println!("cargo:rerun-if-changed=src/hotspot/core_wlan.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    for framework in [
        "CoreLocation",
        "CoreWLAN",
        "Foundation",
        "Security",
        "SecurityFoundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    cc::Build::new()
        .file("src/hotspot/core_wlan.m")
        // Another compiler in PATH may not know Objective-C or the SDK.
        .compiler("/usr/bin/clang")
        .flag("-fobjc-arc")
        .compile("recorders_core_wlan");
}
