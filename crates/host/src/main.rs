use std::process::ExitCode;

fn main() -> ExitCode {
    let args = sshr_proto::dialog::args_without_psn().into_iter().skip(1).collect();
    sshr_host::cli::main(&["sshr-host"], args)
}
