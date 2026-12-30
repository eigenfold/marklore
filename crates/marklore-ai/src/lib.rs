//! The gate's AI data and MCP protocol, independent of the window.

pub mod anchors;
mod channel;
pub mod claude_cli;
pub mod connect;
pub mod edits;
mod library;
pub mod mcp;
pub mod marks;
mod pictures;
pub mod review;
#[cfg_attr(windows, expect(unsafe_code, reason = "the AI program runs in a Win32 job object"))]
mod run_process;
pub mod runs;
pub mod store;
mod tools;
