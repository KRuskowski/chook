//! chook's engine: providers and their clients (OpenAI-compatible and the
//! Claude Messages API), configuration, the file tools with their
//! permissions and sandbox, the Landlock lockdown, saved conversations and
//! the helper-agent supervisor.
//!
//! The terminal UI (the `chook` binary) and `chook serve` are clients of
//! this library; nothing here draws on a terminal except the login
//! prompts and the key reader of [`login`].

pub mod anthropic;
pub mod audit;
pub mod client;
pub mod config;
pub mod editor;
pub mod effort;
pub mod keystore;
pub mod lockdown;
pub mod login;
pub mod models;
pub mod permissions;
pub mod presets;
pub mod providers;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod supervisor;
pub mod term;
pub mod tools;
pub mod trace;
pub mod workspace;
