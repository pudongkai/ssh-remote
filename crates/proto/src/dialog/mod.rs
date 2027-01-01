//! Modal dialogs for the apps' GUI launch mode and the askpass helper:
//! `osascript` on macOS, `MessageBoxW` / `TaskDialogIndirect` on Windows.

use std::ffi::OsString;

#[cfg(not(windows))]
mod macos;
#[cfg(not(windows))]
pub use macos::{alert, confirm};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{alert, confirm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertStyle {
    Informational,
    Critical,
}

/// Command line arguments without the `-psn_<n>_<n>` process serial number
/// that older macOS versions add when an app is opened from Finder.
pub fn args_without_psn() -> Vec<OsString> {
    filter_psn(std::env::args_os())
}

fn filter_psn(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter()
        .filter(|a| !a.to_string_lossy().starts_with("-psn_"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psn_argument_is_dropped() {
        let args = [
            "/Applications/X.app/Contents/MacOS/x",
            "-psn_0_12345",
            "serve",
        ]
        .map(OsString::from);
        assert_eq!(
            filter_psn(args),
            ["/Applications/X.app/Contents/MacOS/x", "serve"].map(OsString::from)
        );
    }
}
