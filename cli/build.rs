use std::fs;
use std::path::Path;

const DASHBOARD_PLACEHOLDER: &str = "<!DOCTYPE html><html><body><p>Dashboard not built. Run: cd packages/dashboard &amp;&amp; pnpm build</p></body></html>\n";

/// Ensure `packages/dashboard/out/` exists so `rust-embed` doesn't fail during
/// Rust-only dev builds where the dashboard hasn't been built. The placeholder
/// `index.html` is only written when the directory is completely absent, and
/// every build that embeds it warns.
fn ensure_dashboard_dir() {
    let dashboard_out = Path::new("../packages/dashboard/out");
    let index = dashboard_out.join("index.html");
    println!("cargo:rerun-if-changed=../packages/dashboard/out");
    if !index.exists() {
        let _ = fs::create_dir_all(dashboard_out);
        let _ = fs::write(&index, DASHBOARD_PLACEHOLDER);
    }
    if fs::read_to_string(&index).is_ok_and(|html| html == DASHBOARD_PLACEHOLDER) {
        println!(
            "cargo:warning=packages/dashboard/out is not built, so the binary embeds a placeholder instead of the dashboard. Build from source with `pnpm run build:source`."
        );
    }
}

fn embed_windows_icon() {
    if std::env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") {
        return;
    }
    println!("cargo:rerun-if-changed=ui/browserlite.rc");
    println!("cargo:rerun-if-changed=ui/art/browserlite.ico");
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
    let res = Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("browserlite.res");
    let status = std::process::Command::new(sdk.unwrap_or_else(|| "rc.exe".into()))
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg("ui/browserlite.rc")
        .status()
        .expect("Windows SDK resource compiler is required for the app icon");
    assert!(status.success(), "Failed to compile BrowserLite icon");
    println!("cargo:rustc-link-arg-bin=BrowserLite={}", res.display());
}

fn main() {
    embed_windows_icon();
    ensure_dashboard_dir();
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-light".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/monitor.slint", config).unwrap();
}
