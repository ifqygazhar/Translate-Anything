use translate_anything::mcp_server::run_mcp_stdio;

fn main() {
    let code = run_mcp_stdio();
    std::process::exit(code);
}
