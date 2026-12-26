use cli_command_kit::Mode;

fn main() {
    let (mut output, mut errors) = (std::io::stdout().lock(), std::io::stderr());
    std::process::exit(job_ledger::cli::run(
        std::env::args_os(),
        Mode::from_env(),
        &mut output,
        &mut errors,
    ));
}
