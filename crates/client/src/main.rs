//! `sshr`: the console executable (command line, `sshr host ...`, askpass helper).

fn main() -> std::process::ExitCode {
    sshr_client::main()
}
