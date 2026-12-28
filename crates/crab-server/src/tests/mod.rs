//! Shared fixtures and recovery checks; test cases stay with their owners.

pub(crate) mod actions;
pub(crate) mod archive;
pub(crate) mod auth_state;
pub(crate) mod git;
pub(crate) mod git_host;
pub(crate) mod http;
pub(crate) mod organization_sources;
#[cfg(unix)]
pub(crate) mod requests;
pub(crate) mod s3;
pub(crate) mod server;
pub(crate) mod table_data;
pub(crate) mod xet;

#[cfg(unix)]
pub(crate) mod tls;
