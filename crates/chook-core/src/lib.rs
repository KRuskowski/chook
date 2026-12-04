//! chook's engine: providers and their clients (OpenAI-compatible and the
//! Claude Messages API), configuration, the file tools with their
//! permissions and sandbox, the Landlock lockdown, saved conversations and
//! the helper-agent supervisor, and the client of MCP servers.
//!
//! [`engine::Engine`] runs a session and reports everything it does as
//! [`chook_protocol::Event`]s. The terminal UI (the `chook` binary) and
//! `chook serve` are clients of it; nothing here draws on a terminal
//! except the login prompts and the key reader of [`login`].

pub mod agent;
pub mod anthropic;
#[cfg(windows)]
pub mod appcontainer;
pub mod arguments;
pub mod attach;
pub mod audit;
pub mod board;
pub mod callids;
pub mod capture;
pub mod chat;
pub mod checkpoints;
pub mod choice;
pub mod client;
pub mod config;
pub mod config_edit;
pub mod context;
pub mod custom_commands;
pub mod documents;
pub mod editor;
pub mod effort;
pub mod engine;
pub mod events;
pub mod help;
pub mod helpers;
pub mod hooks;
pub mod hygiene;
pub mod instruction_files;
pub mod instruction_sources;
pub mod keystore;
pub mod limits;
pub mod lockdown;
pub mod login;
pub mod mcp;
pub mod memory;
pub mod models;
pub mod office;
pub mod paths;
pub mod permissions;
pub mod presets;
pub mod projects;
pub mod proto;
pub mod providers;
pub mod registry;
pub mod relaunch;
pub mod retrieval;
pub mod run;
pub mod sandbox;
pub mod scratch;
pub mod settings;
pub mod sizes;
pub mod store;
pub mod supervisor;
pub mod tasks;
pub mod team;
pub mod term;
pub mod textcalls;
pub mod tools;
pub mod trace;
pub mod updates;
pub mod user_files;
pub mod web;
pub mod workspace;
