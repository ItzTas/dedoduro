pub mod admin;
mod api;
pub mod app;
pub mod auth;
pub mod config;
mod confirm;
pub mod logging;
mod mcp;
pub mod oauth;
mod ops;
mod page;
mod passkey;
mod preview;
pub use oauth::{ClientDocuments, FetchError, HttpDocuments};
pub mod serve;
pub mod storage;
mod upload;

const INTERNAL: &str = "internal error; the server log has the details";
