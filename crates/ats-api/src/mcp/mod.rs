//! The embedded MCP server, `POST /mcp` (MCP spec §6, ADR 0020 B2).
//!
//! - [`transport`]: the HTTP rules: authentication, limits, headers, and the methods.
//! - [`envelope`]: the strict JSON-RPC 2.0 parser and response writer, pure functions of bytes.
//! - [`registry`]: the tool catalog and dispatch. A tool is a thin adapter around the function
//!   its REST route calls, never a copy of its rules.

pub mod envelope;
pub mod registry;
pub mod transport;
