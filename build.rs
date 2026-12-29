fn main() {
    println!("cargo:rerun-if-changed=src/vdisplay.m");
    println!("cargo:rerun-if-changed=src/dockguard.m");
    println!("cargo:rerun-if-changed=src/app.m");
    println!("cargo:rerun-if-changed=src/input.m");
    println!("cargo:rerun-if-changed=src/viewer.html");
    // Stamp for the iPad page, so the log shows which page version the iPad runs.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    println!("cargo:rustc-env=RP_BUILD={now}");
    cc::Build::new()
        .file("src/vdisplay.m")
        .file("src/dockguard.m")
        .file("src/app.m")
        .file("src/input.m")
        .flag("-fobjc-arc")
        .compile("rpvdisplay");
    // The screencapturekit Swift bridge needs libswiftCompatibility56 at link time. It sits
    // next to whichever Swift xcrun picks: Command Line Tools or Xcode.app.
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    let swift = std::process::Command::new("xcrun").args(["--find", "swift"]).output();
    match swift {
        Ok(out) if out.status.success() => {
            let swift = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            let lib = swift.parent().and_then(|bin| bin.parent()).map(|usr| usr.join("lib/swift/macosx"));
            match lib {
                Some(dir) if dir.join("libswiftCompatibility56.a").exists() => {
                    println!("cargo:rustc-link-search=native={}", dir.display())
                }
                _ => println!("cargo:warning=Swift compatibility libraries not found next to {}", swift.display()),
            }
        }
        _ => println!("cargo:warning=xcrun could not find swift: install Xcode or the Command Line Tools (xcode-select --install)"),
    }
    for fw in ["Foundation", "CoreGraphics", "ApplicationServices", "AppKit", "CoreImage", "ServiceManagement", "UserNotifications"] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
}
