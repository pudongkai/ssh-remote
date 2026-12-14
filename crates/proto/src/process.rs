//! Creation options for helper processes (ssh, schtasks, ...).

use std::process::Command;

/// Keeps a console child from opening a console window of its own when the
/// parent has none (a GUI app on Windows). The child then has no console at
/// all, so it cannot prompt on a terminal. No effect on other platforms.
pub fn configure_background(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_program_and_arguments() {
        let mut cmd = Command::new("ssh");
        cmd.arg("-T");
        configure_background(&mut cmd).arg("host");
        assert_eq!(cmd.get_program(), "ssh");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-T", "host"]);
    }
}
