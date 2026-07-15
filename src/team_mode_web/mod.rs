pub mod app;
pub mod axum_adapter;
pub mod dto;
pub mod error;
pub mod read_model;
pub mod routes;
pub mod sse;
pub mod state;

pub use app::{
    TeamModeWebApp, TeamModeWebServerConfig, router, serve, serve_listener,
    serve_listener_with_config,
};
pub use axum_adapter::{router as axum_router, router_with_registry as axum_router_with_registry};
pub use sse::SseConfig;
pub use state::{StaticBundleMode, TeamModeWebState, install_shared_message_service};
