//! Single-entry bounded ZIP extraction helpers (`fabushi_harness::apps::local_catalog`).
//!
//! Used by the cloud marketplace server (`/api/v1/fabushi/apps/packages/{app_id}/cover` and
//! `seed_market_plugins_dir_if_absent`) to read a single declared file (such as `manifest.json`,
//! `signature.ed25519`, or `assets/cover.jpg`) from a `.fapp` ZIP archive without unpacking sibling
//! entries, enforcing strict zip-slip path validation, symlink rejection, and byte caps.

use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::Path;

use zip::ZipArchive;

use super::manifest::validate_safe_archive_rel_path;

fn read_single_zip_entry_from_reader<R: Read + std::io::Seek>(
    reader: R,
    rel_path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let clean_rel = validate_safe_archive_rel_path(rel_path).ok()?;
    let mut archive = ZipArchive::new(reader).ok()?;
    let mut entry = archive.by_name(&clean_rel).ok()?;
    if entry.is_dir() || entry.enclosed_name().is_none() {
        return None;
    }
    if let Some(mode) = entry.unix_mode()
        && (mode & 0o170000) == 0o120000
    {
        return None;
    }
    let cap = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::with_capacity((entry.size() as usize).min(max_bytes));
    entry.by_ref().take(cap).read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

/// Extracts a single named file from an in-memory ZIP/fapp archive with strict path, symlink,
/// and uncompressed byte bounds without decompressing any sibling archive entries.
pub fn extract_single_zip_entry_bounded(
    zip_bytes: &[u8],
    rel_path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    read_single_zip_entry_from_reader(Cursor::new(zip_bytes), rel_path, max_bytes)
}

/// Extracts a single named file directly from an on-disk `.fapp`/`.zip` archive via seekable
/// `File` without loading or decompressing the rest of the archive.
pub fn extract_single_zip_entry_from_file_bounded(
    zip_path: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(zip_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let file = File::open(zip_path).ok()?;
    read_single_zip_entry_from_reader(file, rel_path, max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[test]
    fn extracts_single_zip_entry_from_bytes_and_file_with_bounds() {
        let tmp = TempDir::new().unwrap();
        let fapp_path = tmp.path().join("demo.fapp");
        {
            let f = File::create(&fapp_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zw.start_file("ui/web/index.html", opts).unwrap();
            zw.write_all(b"<html>huge payload</html>").unwrap();
            zw.start_file("assets/cover.jpg", opts).unwrap();
            zw.write_all(b"\xFF\xD8\xFF\xE0FAKEJPG").unwrap();
            zw.finish().unwrap();
        }

        let raw_zip = fs::read(&fapp_path).unwrap();
        let cover_from_bytes =
            extract_single_zip_entry_bounded(&raw_zip, "assets/cover.jpg", 1024)
                .expect("cover bytes from slice");
        assert_eq!(cover_from_bytes, b"\xFF\xD8\xFF\xE0FAKEJPG");

        let cover_from_file =
            extract_single_zip_entry_from_file_bounded(&fapp_path, "assets/cover.jpg", 1024)
                .expect("cover bytes from file");
        assert_eq!(cover_from_file, b"\xFF\xD8\xFF\xE0FAKEJPG");

        // Rejects path traversal and oversized entries fail-closed.
        assert!(extract_single_zip_entry_bounded(&raw_zip, "../escape", 1024).is_none());
        assert!(
            extract_single_zip_entry_from_file_bounded(&fapp_path, "../escape", 1024).is_none()
        );
        assert!(extract_single_zip_entry_bounded(&raw_zip, "assets/cover.jpg", 4).is_none());
    }
}
