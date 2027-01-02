use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread;

use thiserror::Error;

pub const SAND_BOX_UPLOADS_DIR: &str = "/workspace/uploads";
pub const SAND_BOX_WORKSPACE_ROOT: &str = "/workspace";
pub const BOX_PATH_ROOTS: &[&str] = &["/workspace", "/home", "/root"];
pub const DEFAULT_BOX_TRANSFER_MAX_BYTES: usize = 256 * 1024 * 1024;
pub const DEFAULT_BOX_TRANSFER_CONCURRENCY: usize = 4;

pub fn is_box_root_path(path: &str) -> bool {
    BOX_PATH_ROOTS
        .iter()
        .any(|root| path == *root || path.starts_with(&format!("{root}/")))
}

fn normalize_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts = Vec::<&str>::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|part| *part != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            value => parts.push(value),
        }
    }
    if absolute {
        if parts.is_empty() {
            "/".into()
        } else {
            format!("/{}", parts.join("/"))
        }
    } else if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

pub fn resolve_box_workspace_path(box_path: &str) -> String {
    if box_path.starts_with('/') {
        normalize_posix(box_path)
    } else {
        normalize_posix(&format!("{SAND_BOX_WORKSPACE_ROOT}/{box_path}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct BoxTransferError(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct BoxFileUnreadableError(pub String);

pub trait TransferBox<Ctx> {
    type Error: Error + 'static;

    fn download_file(
        &self,
        ctx: &Ctx,
        agent_id: &str,
        path: &str,
    ) -> Result<Vec<u8>, Self::Error>;

    fn upload_file(
        &self,
        ctx: &Ctx,
        agent_id: &str,
        path: &str,
        data: &[u8],
    ) -> Result<(), Self::Error>;
}

pub struct TransferEndpoint<'a, Box> {
    pub box_: &'a Box,
    pub agent_id: &'a str,
    pub path: &'a str,
    pub label: &'a str,
}

fn error_message(error: &(dyn Error + 'static)) -> String {
    error.to_string()
}

pub fn is_source_missing_error(error: &(dyn Error + 'static)) -> bool {
    if error.downcast_ref::<BoxFileUnreadableError>().is_some() {
        return true;
    }
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return true;
    }
    let message = error_message(error).to_ascii_lowercase();
    message.contains("no such file or directory") || message.contains("enoent")
}

pub fn transfer_file_between_boxes<Ctx, Source, Dest>(
    ctx: &Ctx,
    source: TransferEndpoint<'_, Source>,
    dest: TransferEndpoint<'_, Dest>,
    max_bytes: Option<usize>,
) -> Result<usize, BoxTransferError>
where
    Source: TransferBox<Ctx>,
    Dest: TransferBox<Ctx>,
{
    let data = match source.box_.download_file(ctx, source.agent_id, source.path) {
        Ok(data) => data,
        Err(error) => {
            if is_source_missing_error(&error) {
                return Err(BoxTransferError(format!(
                    "source file not found on {}: {}",
                    source.label, source.path
                )));
            }
            return Err(BoxTransferError(format!(
                "failed to read {} from {}: {}",
                source.path,
                source.label,
                error_message(&error)
            )));
        }
    };
    let max_bytes = max_bytes.unwrap_or(DEFAULT_BOX_TRANSFER_MAX_BYTES);
    if data.len() > max_bytes {
        return Err(BoxTransferError(format!(
            "file is too large to transfer: {} on {} is {} bytes, over the {}-byte limit",
            source.path,
            source.label,
            data.len(),
            max_bytes
        )));
    }
    dest.box_
        .upload_file(ctx, dest.agent_id, dest.path, &data)
        .map_err(|error| {
            BoxTransferError(format!(
                "failed to write {} on {}: {}",
                dest.path,
                dest.label,
                error_message(&error)
            ))
        })?;
    Ok(data.len())
}

pub fn for_each_bounded<T, ErrorType, Work>(
    items: &[T],
    limit: usize,
    work: Work,
) -> Result<(), ErrorType>
where
    T: Sync,
    ErrorType: Send,
    Work: Fn(&T) -> Result<(), ErrorType> + Sync,
{
    if items.is_empty() {
        return Ok(());
    }
    let worker_count = limit.max(1).min(items.len());
    let cursor = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let failure = Mutex::new(None::<ErrorType>);

    thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                if failed.load(Ordering::Acquire) {
                    break;
                }
                let index = cursor.fetch_add(1, Ordering::AcqRel);
                let Some(item) = items.get(index) else {
                    break;
                };
                if let Err(error) = work(item) {
                    if !failed.swap(true, Ordering::AcqRel) {
                        *failure.lock().expect("bounded worker failure lock") = Some(error);
                    }
                    break;
                }
            });
        }
    });

    match failure.into_inner().expect("bounded worker failure mutex") {
        Some(error) => Err(error),
        None => Ok(()),
    }
}



