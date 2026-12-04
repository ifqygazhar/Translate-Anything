use translate_anything::cli::run_cli_from;

fn main() {
    let code = run_cli_from(std::env::args_os());
    std::process::exit(code);
}
