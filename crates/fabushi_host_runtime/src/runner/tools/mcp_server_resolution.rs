use std::future::Future;

pub trait McpInstalledServer {
    fn id(&self) -> &str;
    fn server_identifier(&self) -> &str;
}

pub fn resolve_mcp_server_rows_by_identifier_or_legacy_id<'a, T: McpInstalledServer>(
    rows: &'a [T],
    token: &str,
) -> Vec<&'a T> {
    let token = token.trim();
    if token.is_empty() {
        return Vec::new();
    }
    let exact = rows.iter().filter(|row| row.server_identifier() == token).collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    rows.iter().filter(|row| row.id() == token).collect()
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpInstalledListing<T> {
    Read { servers: Vec<T> },
    Unreadable,
}

