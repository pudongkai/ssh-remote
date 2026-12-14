//! `SSHRemote.exe` on Windows: the same program as `sshr`, built as a GUI
//! executable so opening it from the Start menu shows no console window.
//! The command line, sshd and ssh's askpass keep using the console `sshr.exe`.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    sshr_client::main()
}
