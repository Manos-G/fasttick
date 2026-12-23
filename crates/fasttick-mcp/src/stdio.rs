//! Newline-delimited JSON-RPC stdio transport for standalone `fasttick-mcp`.

use std::io::{self, BufRead, Write};

use crate::protocol::{DispatchOutcome, McpBackend, dispatch_raw};

/// Runs the MCP server over `stdin` / `stdout` until EOF.
pub fn run_stdio(backend: &dyn McpBackend) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let DispatchOutcome::Response(resp) = dispatch_raw(backend, trimmed) {
            serde_json::to_writer(&mut out, &resp)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}
