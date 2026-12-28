use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(any(test, feature = "upstream-cli-tests"))]
mod command;
#[cfg(any(test, feature = "upstream-cli-tests"))]
pub use command::run_install;

pub fn get_browsers_dir() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agent-browser")
        .join("browsers")
}

pub fn find_installed_chrome() -> Option<PathBuf> {
    let browsers_dir = get_browsers_dir();
    let debug = std::env::var("AGENT_BROWSER_DEBUG").is_ok();

    if debug {
        let _ = writeln!(
            io::stderr(),
            "[chrome-search] home_dir={:?} browsers_dir={}",
            std::env::home_dir(),
            browsers_dir.display()
        );
    }

    if !browsers_dir.exists() {
        if debug {
            let _ = writeln!(io::stderr(), "[chrome-search] browsers_dir does not exist");
        }
        return None;
    }

    let entries = match fs::read_dir(&browsers_dir) {
        Ok(entries) => entries,
        Err(e) => {
            let _ = writeln!(
                io::stderr(),
                "Warning: cannot read Chrome cache directory {}: {}",
                browsers_dir.display(),
                e
            );
            return None;
        }
    };

    let mut versions: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let matches = e
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("chrome-"));
            if debug {
                let _ = writeln!(
                    io::stderr(),
                    "[chrome-search] entry {:?} matches={}",
                    e.file_name(),
                    matches
                );
            }
            matches
        })
        .collect();

    versions.sort_by(|a, b| compare_chrome_dir_names(&a.file_name(), &b.file_name()));

    for entry in versions {
        let dir = entry.path();
        if let Some(bin) = chrome_binary_in_dir(&dir) {
            let exists = bin.exists();
            if debug {
                let _ = writeln!(
                    io::stderr(),
                    "[chrome-search] candidate {} exists={}",
                    bin.display(),
                    exists
                );
            }
            if exists {
                return Some(bin);
            }
        } else if debug {
            let _ = writeln!(
                io::stderr(),
                "[chrome-search] no binary found in {}",
                dir.display()
            );
        }
    }

    if debug {
        let _ = writeln!(io::stderr(), "[chrome-search] no installed Chrome found");
    }
    None
}

/// Splits a `chrome-<version>` cache directory name into its numeric version
/// segments, or `None` when the name is not a dotted Chrome version.
fn chrome_version_segments(name: &OsStr) -> Option<Vec<u64>> {
    name.to_str()?
        .strip_prefix("chrome-")?
        .split('.')
        .map(|segment| segment.parse::<u64>().ok())
        .collect()
}

/// Orders installed Chrome cache directories newest build first, so the first
/// entry that holds a Chrome binary is the build to launch.
///
/// The version segments compare as numbers, one segment at a time, so
/// `chrome-158.0.8127.107` ranks above `chrome-158.0.8127.91` and
/// `chrome-100.0.4896.60` above `chrome-99.0.4844.51`. Comparing the directory
/// names as text gets both backwards, because `9` sorts above `1`. A name that
/// is not a dotted version sorts after every version, in reverse text order as
/// before.
fn compare_chrome_dir_names(a: &OsStr, b: &OsStr) -> Ordering {
    match (chrome_version_segments(a), chrome_version_segments(b)) {
        (Some(a_segments), Some(b_segments)) => b_segments.cmp(&a_segments).then_with(|| b.cmp(a)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

fn chrome_binary_in_dir(dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let app =
            dir.join("Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing");
        if app.exists() {
            return Some(app);
        }
        let inner = dir.join("chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing");
        if inner.exists() {
            return Some(inner);
        }
        let inner_x64 = dir.join(
            "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        );
        if inner_x64.exists() {
            return Some(inner_x64);
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        linux_chrome_binary_in_dir(dir)
    }

    #[cfg(target_os = "windows")]
    {
        let bin = dir.join("chrome.exe");
        if bin.exists() {
            return Some(bin);
        }
        let inner = dir.join("chrome-win64/chrome.exe");
        if inner.exists() {
            return Some(inner);
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_chrome_binary_in_dir(dir: &Path) -> Option<PathBuf> {
    for rel in [
        "chrome",
        "chrome-linux64/chrome",
        "chrome-linux-arm64/chrome",
    ] {
        let candidate = dir.join(rel);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}
