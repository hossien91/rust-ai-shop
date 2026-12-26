/// Simple pagination support with Option<nextCursor>.
///
/// This module provides a generic pagination cursor type that can be used
/// across the MCP client, server, and host. The cursor is an optional string
/// that the server provides to indicate more results are available.
///
/// This is no_std compatible with alloc.

pub mod pagination;

pub use pagination::*;
