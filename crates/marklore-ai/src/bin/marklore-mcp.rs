#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    marklore_ai::mcp::run_headless(env!("CARGO_PKG_VERSION"));
}
