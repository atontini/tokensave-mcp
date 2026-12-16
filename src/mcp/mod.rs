//! MCP (Model Context Protocol) server for the code graph.
//!
//! Provides a JSON-RPC 2.0 interface over stdio so that AI assistants can
//! query the code graph interactively. Exposes tools for searching, context
//! building, call graph traversal, impact analysis, and more.

pub(crate) mod constants;
pub(crate) mod graph_scope;
pub(crate) mod index_build;
pub(crate) mod index_completeness;
mod index_verify;
pub(crate) mod lifecycle;

/// Opt-in filesystem watcher for `serve` (#937).
pub mod fs_watch;

/// Choosing a project from the MCP client's roots.
pub mod roots;

/// MCP server implementation.
pub mod server;

/// Tool definitions and dispatch.
pub mod tools;

/// JSON-RPC 2.0 transport types.
pub mod transport;

/// Appended to the MCP `initialize` instructions when the host reports
/// Caveman cooperation (see
/// [`crate::host_services::HostServices::caveman_cooperation_enabled`]).
/// It assigns responsibilities and never describes Caveman internals.
pub const CAVEMAN_COOPERATION_INSTRUCTIONS: &str = " If Caveman is active in this session, it \
    governs only your prose. Keep using targeted tokensave queries for an indexed project \
    (check tokensave_status if readiness is uncertain) and do not repeat broad exploration \
    after a sufficient result. Quote code, identifiers, paths, line numbers, signatures, \
    errors and numbers from tokensave results exactly; never compress or paraphrase them. \
    User instructions take precedence.";

pub use server::McpServer;
pub use tools::{
    get_tool_definitions, handle_tool_call, handle_tool_call_with_session, SessionState,
    ToolDefinition,
};
pub use transport::{
    ErrorCode, JsonRpcError, JsonRpcRequest, JsonRpcResponse, McpReader, McpTransport, McpWriter,
    StdioTransport,
};
