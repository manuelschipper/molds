//! Filesystem-facing application layer and shipped `molds` CLI.

#[cfg(not(unix))]
compile_error!("molds supports Unix only");

pub mod app;
pub mod args;
pub mod builtin_docs;
pub mod cli_error;
mod commands;
pub mod config;
mod config_init;
mod extension_recipe;
mod local_postgres;
mod owner_only_permissions;
mod postgres_download;
mod profile_package;
mod project_selection;
mod read_retry;
pub mod sealed_environment;
pub mod terminal;
