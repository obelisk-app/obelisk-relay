#![recursion_limit = "512"]

pub mod admin;
pub mod app_state;
pub mod blacklist;
pub mod compaction;
pub mod config;
pub mod connection_limits;
pub mod create_client;
pub mod error;
pub mod follow_sync;
pub mod group;
pub mod group_state_filter;
pub mod groups;
pub mod groups_event_processor;
pub mod handler;
pub mod invite_api;
pub mod metrics;
pub mod metrics_handler;
pub mod obelisk_api;
pub mod obelisk_index;
pub mod pruner;
pub mod reference_accounts;
pub mod relay_invites;
mod connection_budget;
#[cfg(test)]
pub mod relay_middleware_integration_tests;
#[cfg(test)]
pub mod relay_middleware_tests;
pub mod reports;
pub mod sampled_metrics_handler;
pub mod search_capability_middleware;
pub mod server;
pub mod storage_history;
pub mod unindexed_query;
pub mod update;
pub mod utils;
pub mod validation_middleware;
pub mod version;
pub mod whitelist;
pub mod wot;
pub mod wot_admission_middleware;
pub mod wot_graph;

#[cfg(test)]
pub mod test_utils;

// Re-export commonly used items
pub use app_state::HttpServerState;
pub use groups::{Group, Groups, KIND_GROUP_USER_JOIN_REQUEST_9021};
pub use relay_builder::Error;
pub use relay_builder::RelayDatabase;
pub use relay_builder::StoreCommand;
pub use server::ServerState;
