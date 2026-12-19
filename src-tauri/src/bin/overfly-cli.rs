//! Console-subsystem CLI & MCP entrypoint for Overfly (`overfly-cli`).
//! Use this binary in PowerShell, scripts, or MCP client configs (`overfly-cli mcp`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = overfly_lib::cli::dispatch_cli(&args) {
        std::process::exit(code);
    }
    overfly_lib::cli::print_usage();
}
