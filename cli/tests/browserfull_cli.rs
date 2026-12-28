use std::process::Command;

#[test]
fn browserfull_rejects_removed_entry_points_even_in_compatibility_builds() {
    let bin = env!("CARGO_BIN_EXE_BrowserFull");
    for args in [
        &["mcp", "call", "agent_browser_stream_status"][..],
        &["dashboard", "status"],
        &["install"],
        &["upgrade"],
        &["doctor"],
        &["chat"],
        &["skills", "list"],
        &["pip"],
        &["plugin", "list"],
        &["session", "list"],
    ] {
        let out = Command::new(bin).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Use --mcp"));
    }
}

#[test]
fn browserfull_help_and_version_identify_the_packaged_app() {
    for arg in ["--help", "--version"] {
        let out = Command::new(env!("CARGO_BIN_EXE_BrowserFull"))
            .arg(arg)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("BrowserFull"), "{text}");
        assert!(!text.contains("agent-browser install"), "{text}");
    }
}
