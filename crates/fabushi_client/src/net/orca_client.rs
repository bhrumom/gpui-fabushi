//! Legacy `OrcaClient` compatibility shim delegating directly to canonical [`FabushiClient`]
//! (`/api/v1/fabushi/*`) with zero `orca_core` dependency.

pub use crate::net::fabushi_client::{
    FabushiClient as OrcaClient, FabushiClientError as OrcaClientError,
    extract_fabushi_error_fields as extract_orca_error_fields,
};
