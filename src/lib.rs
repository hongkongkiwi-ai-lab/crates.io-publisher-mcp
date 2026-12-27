#[cfg(feature = "native")]
pub mod api;
#[cfg(feature = "native")]
pub mod audit;
#[cfg(feature = "native")]
pub mod auth;
#[cfg(feature = "native")]
pub mod credentials;
pub mod http_backend;
pub mod mode;
#[cfg(feature = "native")]
pub mod ops;
pub mod scopes;
#[cfg(feature = "native")]
pub mod server;
pub mod validation;
pub mod worker_core;

#[cfg(feature = "native")]
pub use auth::{Cookie, CookieSource, Token, TokenSource, resolve_cookie, resolve_token};
pub use mode::Mode;
#[cfg(feature = "native")]
pub use server::{CratesIoServer, ServerConfig};

pub const USER_AGENT: &str = concat!(
    "cratesdotio-mcp/",
    env!("CARGO_PKG_VERSION"),
    " (MCP server for crates.io)"
);

pub const DEFAULT_BASE_URL: &str = "https://crates.io";
