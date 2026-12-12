//! The GitHub side: HTTP transport (`http`, lane C) and GraphQL query strings (`queries`, lane D).
#![allow(dead_code)] // skeleton: remove once the commands use everything below

pub mod http;
pub mod queries;
pub mod sanitize;
