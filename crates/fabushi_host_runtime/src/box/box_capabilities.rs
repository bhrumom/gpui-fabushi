use std::fmt;

use crate::ports::r#box::{
    BoxEnvironmentSyncUnsupportedError, BoxMcpUnsupportedError,
};

pub trait CapableBox<Ctx> {
    type Description;
    type EnvironmentUpdate;
    type McpLoadResult;
    type McpAccessor;
    type Error;

    fn max_windows(&self) -> Option<u32> {
        None
    }

    fn agent_window_index(&self, _agent_id: &str) -> Option<u32> {
        None
    }

    fn terminals_folder(&self) -> Option<String> {
        None
    }

    fn is_available(&self) -> Option<Result<bool, Self::Error>> {
        None
    }

    fn is_preparing(&self, _agent_id: &str) -> Option<bool> {
        None
    }

    fn description(&self) -> Option<Self::Description> {
        None
    }

    fn apply_environment(
        &mut self,
        _ctx: &Ctx,
        _update: Self::EnvironmentUpdate,
    ) -> Option<Result<(), Self::Error>> {
        None
    }

    fn load_mcp_servers(
        &mut self,
        _ctx: &Ctx,
        _config_json: &str,
    ) -> Option<Result<Self::McpLoadResult, Self::Error>> {
        None
    }

    fn mcp_resource_accessor(
        &mut self,
        _ctx: &Ctx,
    ) -> Option<Result<Self::McpAccessor, Self::Error>> {
        None
    }
}

#[derive(Debug)]
pub enum BoxCapabilityCallError<E> {
    EnvironmentUnsupported(BoxEnvironmentSyncUnsupportedError),
    McpUnsupported(BoxMcpUnsupportedError),
    Inner(E),
}

impl<E: fmt::Display> fmt::Display for BoxCapabilityCallError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnvironmentUnsupported(error) => error.fmt(formatter),
            Self::McpUnsupported(error) => error.fmt(formatter),
            Self::Inner(error) => error.fmt(formatter),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for BoxCapabilityCallError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EnvironmentUnsupported(error) => Some(error),
            Self::McpUnsupported(error) => Some(error),
            Self::Inner(error) => Some(error),
        }
    }
}

pub fn box_max_windows<Ctx, Box>(box_: &Box) -> u32
where
    Box: CapableBox<Ctx>,
{
    box_.max_windows().unwrap_or(1)
}









