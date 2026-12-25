fn main() -> std::process::ExitCode {
    giffy::cli::run(std::env::args_os().skip(1)).into()
}
