use std::process::Command;

#[test]
fn browserlite_rejects_removed_entry_points_even_in_compatibility_builds() {
    let bin = env!("CARGO_BIN_EXE_BrowserLite");
    for args in [
        &["mcp", "call", "agent_browser_stream_status"][..],
        &["dashboard", "status"],
        &["plugin", "list"],
        &["session", "list"],
    ] {
        let out = Command::new(bin).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Use --mcp"));
    }
}
