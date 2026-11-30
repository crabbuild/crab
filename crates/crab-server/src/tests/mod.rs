//! Shared fixtures and recovery checks; test cases stay with their owners.

pub(crate) mod archive;
pub(crate) mod auth;
pub(crate) mod git;
pub(crate) mod git_host;
pub(crate) mod http;
pub(crate) mod server;
pub(crate) mod storage;
pub(crate) mod xet;

#[cfg(unix)]
pub(crate) mod tls;
