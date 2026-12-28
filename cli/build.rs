use std::fs;
use std::path::Path;

fn embed_windows_icon() {
    if std::env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") {
        return;
    }
    println!("cargo:rerun-if-changed=ui/browserfull.rc");
    println!("cargo:rerun-if-changed=ui/art/browserfull.ico");
    // Cargo can locate the MSVC linker without putting the SDK tools on PATH.
    let sdk = std::env::var_os("ProgramFiles(x86)")
        .map(|dir| Path::new(&dir).join("Windows Kits/10/bin"))
        .and_then(|bin| fs::read_dir(bin).ok())
        .and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path().join("x64/rc.exe"))
                .filter(|path| path.is_file())
                .max()
        });
    let res = Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("browserfull.res");
    let status = std::process::Command::new(sdk.unwrap_or_else(|| "rc.exe".into()))
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg("ui/browserfull.rc")
        .status()
        .expect("Windows SDK resource compiler is required for the app icon");
    assert!(status.success(), "Failed to compile BrowserFull icon");
    println!("cargo:rustc-link-arg-bin=BrowserFull={}", res.display());
}

fn main() {
    embed_windows_icon();
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-light".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/monitor.slint", config).unwrap();
}
