//! Output formatting shared by the commands: JSON (`json`), time (`time`), tab rows (`table`), `-q` (`jq`).
//! Lane F owns all four files. The skeleton has the signatures with documented defaults.
#![allow(dead_code)] // skeleton: remove once the commands use everything below

pub mod jq;
pub mod json;
pub mod table;
pub mod time;
