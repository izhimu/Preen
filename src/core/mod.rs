//! Core domain model, declarative registry, unified skill store, mainstream skill catalog,
//! safe drift-aware skill sync engine, instant non-destructive apply engine, and on-demand MCP
//! handshake prober.

pub mod agent_lifecycle;
pub mod agent_manager;
pub mod apply;
pub mod flow_compile;
pub mod flow_context;
pub mod flow_snapshot;
pub mod flow_tasks;
pub mod mcp_probe;
pub mod model;
pub mod provider_quota;
pub mod registry;
pub mod skill_catalog;
pub mod skill_store;
pub mod skill_sync;
pub mod workflow;
