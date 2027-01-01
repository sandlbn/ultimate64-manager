use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use walkdir::WalkDir;

use crate::dir_preview::ContentPreview;
use crate::disk_image::{self, DiskInfo};

/// Timeout for FTP operations to prevent hangs when device goes offline
pub const FTP_TIMEOUT_SECS: u64 = 15;
/// Longer timeout for directory uploads which may take time
pub const FTP_UPLOAD_DIR_TIMEOUT_SECS: u64 = 120;
/// Longer timeout for content preview downloads (PDFs can be large)
pub const FTP_PREVIEW_TIMEOUT_SECS: u64 = 60;

/// Shared progress state between async FTP tasks and the UI.
/// Updated by blocking tasks, polled by iced subscription every 250ms.
#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub current: usize,
    pub total: usize,
    pub current_file: String,
    pub operation: String, // "Downloading", "Uploading", "Deleting", etc.
    pub done: bool,
    pub cancelled: bool,
    pub started_at: std::time::Instant,
    /// Optional byte-level progress for large file transfers
    pub bytes_transferred: u64,
    pub bytes_total: u64,
}

/// Disk format chosen in the create-disk dialog
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiskCreateType {
    D64,
    /// 40-track 1541 image. Only the device can format one: the extended BAM
    /// layout for tracks 36–40 is DOS-specific, so the local builder does not
    /// guess at it.
    ///
    /// `files:create_d64` accepts any count from 35 to 41; 40 is the extension
    /// that tools and fast loaders actually agree on, so it is the only one
    /// offered here rather than a second number to get wrong.
    D64Ext40,
    D71,
    D81,
    /// CMD native partition, sized in 64 KB tracks. Has no local equivalent at
    /// all — the format only exists through the device's own create call.
    Dnp,
}

impl std::fmt::Display for DiskCreateType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiskCreateType::D64 => write!(f, "D64  (1541 · 35 tracks · 174 KB)"),
            DiskCreateType::D64Ext40 => write!(f, "D64  (1541 · 40 tracks · 196 KB)"),
            DiskCreateType::D71 => write!(f, "D71  (1571 · 349 KB)"),
            DiskCreateType::D81 => write!(f, "D81  (1581 · 800 KB)"),
            DiskCreateType::Dnp => write!(f, "DNP  (native partition · 64 KB per track)"),
        }
    }
}

/// Smallest and largest DNP size the format allows, in 64 KB tracks. A native
/// partition addresses at most 255 tracks of 256 sectors, i.e. just under
/// 16 MB.
pub const DNP_TRACKS_MIN: u32 = 1;
pub const DNP_TRACKS_MAX: u32 = 255;
/// A 1 MB partition — large enough to be worth making, small enough to format
/// quickly on the device.
pub const DNP_TRACKS_DEFAULT: u32 = 16;

impl DiskCreateType {
    /// Every format offered in the dialog, in the order they are shown.
    pub const ALL: [DiskCreateType; 5] = [
        DiskCreateType::D64,
        DiskCreateType::D64Ext40,
        DiskCreateType::D71,
        DiskCreateType::D81,
        DiskCreateType::Dnp,
    ];

    /// Short label for the format button.
    pub fn short_label(&self) -> &'static str {
        match self {
            DiskCreateType::D64 => "D64",
            DiskCreateType::D64Ext40 => "D64·40",
            DiskCreateType::D71 => "D71",
            DiskCreateType::D81 => "D81",
            DiskCreateType::Dnp => "DNP",
        }
    }

    /// Conventional file extension.
    pub fn extension(&self) -> &'static str {
        match self {
            DiskCreateType::D64 | DiskCreateType::D64Ext40 => "d64",
            DiskCreateType::D71 => "d71",
            DiskCreateType::D81 => "d81",
            DiskCreateType::Dnp => "dnp",
        }
    }

    /// Whether this format can only be produced by the device's own create
    /// call, so the build-locally-then-upload fallback cannot stand in for it.
    pub fn needs_device_format(&self) -> bool {
        matches!(self, DiskCreateType::D64Ext40 | DiskCreateType::Dnp)
    }

    /// Whether the dialog should ask for a track count for this format.
    pub fn takes_track_count(&self) -> bool {
        matches!(self, DiskCreateType::Dnp)
    }
}

/// Read the DNP track count out of the dialog field.
///
/// The firmware requires `tracks` for a DNP and has no default to fall back on,
/// so an unparseable or out-of-range entry has to be caught before the request
/// rather than relayed as a 400.
pub fn parse_dnp_tracks(s: &str) -> Result<u32, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "DNP size: enter a track count between {} and {}",
            DNP_TRACKS_MIN, DNP_TRACKS_MAX
        ));
    }
    let tracks: u32 = trimmed
        .parse()
        .map_err(|_| format!("DNP size: \"{}\" is not a track count", trimmed))?;
    if !(DNP_TRACKS_MIN..=DNP_TRACKS_MAX).contains(&tracks) {
        return Err(format!(
            "DNP size: {} tracks is outside the {}–{} the format allows",
            tracks, DNP_TRACKS_MIN, DNP_TRACKS_MAX
        ));
    }
    Ok(tracks)
}

/// Human-readable size of a DNP with `tracks` tracks of 64 KB.
pub fn dnp_size_label(tracks: u32) -> String {
    let kib = tracks as u64 * 64;
    if kib >= 1024 {
        format!("{:.1} MB", kib as f64 / 1024.0)
    } else {
        format!("{} KB", kib)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteFileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub path: String,
}

/// `std::io::Read` wrapper that ticks `bytes_transferred` on the shared
/// TransferProgress as bytes flow. Lets the UI progress bar update during a
/// single large upload instead of jumping 0 → 100% when the file finishes.
pub struct ProgressReader<R: std::io::Read> {
    pub inner: R,
    pub progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
}

impl<R: std::io::Read> std::io::Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            if let Ok(mut g) = self.progress.lock() {
                if let Some(ref mut p) = *g {
                    p.bytes_transferred = p.bytes_transferred.saturating_add(n as u64);
                }
            }
        }
        Ok(n)
    }
}

// ─── Delete via FTP ───────────────────────────────────────────────────────────

/// Delete a list of remote paths. Directories are deleted recursively.
/// `paths_with_type` is `(remote_path, is_dir)`.
pub async fn delete_ftp(
    host: String,
    paths_with_type: Vec<(String, bool)>,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<String, String> {
    let total = paths_with_type.len();
    log::info!("FTP: Deleting {} item(s)", total);

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_UPLOAD_DIR_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;

            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(30)))
                .ok();
            ftp.get_ref()
                .set_write_timeout(Some(Duration::from_secs(30)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            let mut deleted = 0usize;
            let mut errors: Vec<String> = Vec::new();

            for (i, (path, is_dir)) in paths_with_type.iter().enumerate() {
                let name = path.rsplit('/').next().unwrap_or(path).to_string();

                // Update progress
                if let Ok(mut g) = progress.lock() {
                    if let Some(ref mut p) = *g {
                        p.current = i;
                        p.current_file = name.clone();
                    }
                }

                if *is_dir {
                    match delete_dir_recursive_ftp(&mut ftp, path) {
                        Ok(count) => deleted += count,
                        Err(e) => errors.push(format!("{}: {}", name, e)),
                    }
                } else {
                    match ftp.rm(path) {
                        Ok(_) => {
                            deleted += 1;
                            log::debug!("FTP: Deleted file {}", path);
                        }
                        Err(e) => errors.push(format!("{}: {}", name, e)),
                    }
                }
            }

            // Mark progress done
            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.current = total;
                    p.done = true;
                }
            }

            let _ = ftp.quit();

            let mut msg = format!("Deleted {} item(s)", deleted);
            if !errors.is_empty() {
                msg.push_str(&format!(" ({} errors)", errors.len()));
                for e in errors.iter().take(3) {
                    log::warn!("Delete error: {}", e);
                }
            }
            Ok(msg)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Delete timed out".to_string()),
    }
}

/// Recursively delete a remote directory and all its contents via FTP.
/// Returns the number of items deleted.
pub fn delete_dir_recursive_ftp(
    ftp: &mut suppaftp::FtpStream,
    remote_path: &str,
) -> Result<usize, String> {
    let mut deleted = 0usize;

    // List contents
    let entries = ftp
        .list(Some(remote_path))
        .map_err(|e| format!("List {}: {}", remote_path, e))?;

    for line in &entries {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 9 {
            continue;
        }
        let name = parts[8..].join(" ");
        if name == "." || name == ".." {
            continue;
        }
        let is_dir = line.starts_with('d');
        let child = format!("{}/{}", remote_path.trim_end_matches('/'), name);

        if is_dir {
            deleted += delete_dir_recursive_ftp(ftp, &child)?;
        } else {
            match ftp.rm(&child) {
                Ok(_) => {
                    deleted += 1;
                    log::debug!("FTP: Deleted {}", child);
                }
                Err(e) => log::warn!("FTP: Failed to delete {}: {}", child, e),
            }
        }
    }

    // Now remove the (now-empty) directory itself
    match ftp.rmdir(remote_path) {
        Ok(_) => {
            deleted += 1;
            log::debug!("FTP: Removed directory {}", remote_path);
        }
        Err(e) => log::warn!("FTP: Failed to rmdir {}: {}", remote_path, e),
    }

    Ok(deleted)
}

// ─── Rename via FTP ───────────────────────────────────────────────────────────

/// Rename/move a remote file or directory using FTP RNFR/RNTO.
pub async fn rename_ftp(
    host: String,
    old_path: String,
    new_path: String,
    password: Option<String>,
) -> Result<String, String> {
    log::info!("FTP: Renaming {} → {}", old_path, new_path);

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;

            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(15)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            let new_name = new_path.rsplit('/').next().unwrap_or(&new_path).to_string();

            ftp.rename(&old_path, &new_path)
                .map_err(|e| format!("Rename failed: {}", e))?;

            let _ = ftp.quit();

            Ok(format!("Renamed to {}", new_name))
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Rename timed out".to_string()),
    }
}

pub async fn fetch_files_ftp(
    host: String,
    path: String,
    password: Option<String>,
) -> Result<Vec<RemoteFileEntry>, String> {
    log::info!("FTP: Listing {} on {}", path, host);

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;

            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(10)))
                .ok();
            ftp.get_ref()
                .set_write_timeout(Some(Duration::from_secs(10)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            let ftp_path = if path.is_empty() || path == "/" {
                "/"
            } else {
                &path
            };
            ftp.cwd(ftp_path)
                .map_err(|e| format!("Cannot access {}: {}", ftp_path, e))?;

            let list = ftp
                .list(None)
                .map_err(|e| format!("FTP list failed: {}", e))?;

            let mut entries = Vec::new();
            for line in list {
                if let Some(entry) = parse_ftp_line(&line, &path) {
                    if entry.name != "." && entry.name != ".." {
                        entries.push(entry);
                    }
                }
            }

            entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            });

            let _ = ftp.quit();
            Ok(entries)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP list timed out - device may be offline".to_string()),
    }
}

pub fn parse_ftp_line(line: &str, parent_path: &str) -> Option<RemoteFileEntry> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    if line.len() > 10 && (line.starts_with('d') || line.starts_with('-') || line.starts_with('l'))
    {
        let is_dir = line.starts_with('d');
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 9 {
            let size: u64 = parts.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
            let name = parts[8..].join(" ");
            if name.is_empty() || name == "." || name == ".." {
                return None;
            }
            let entry_path = if parent_path == "/" {
                format!("/{}", name)
            } else {
                format!("{}/{}", parent_path.trim_end_matches('/'), name)
            };
            return Some(RemoteFileEntry {
                name,
                is_dir,
                size,
                path: entry_path,
            });
        }
    }

    if line.contains("<DIR>") {
        let parts: Vec<&str> = line.split("<DIR>").collect();
        if parts.len() == 2 {
            let name = parts[1].trim().to_string();
            if name.is_empty() || name == "." || name == ".." {
                return None;
            }
            let entry_path = if parent_path == "/" {
                format!("/{}", name)
            } else {
                format!("{}/{}", parent_path.trim_end_matches('/'), name)
            };
            return Some(RemoteFileEntry {
                name,
                is_dir: true,
                size: 0,
                path: entry_path,
            });
        }
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    if !parts.is_empty() {
        let name = parts[0].to_string();
        let is_dir = name.ends_with('/');
        let name = name.trim_end_matches('/').to_string();
        if name.is_empty() || name == "." || name == ".." {
            return None;
        }
        let size: u64 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let entry_path = if parent_path == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", parent_path.trim_end_matches('/'), name)
        };
        return Some(RemoteFileEntry {
            name,
            is_dir,
            size,
            path: entry_path,
        });
    }

    None
}

pub async fn download_file_ftp_preview(
    host: String,
    remote_path: String,
    password: Option<String>,
) -> Result<(String, Vec<u8>), String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_PREVIEW_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(120)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            let filename = remote_path.rsplit('/').next().unwrap_or("file").to_string();
            let mut reader = ftp
                .retr_as_stream(&remote_path)
                .map_err(|e| format!("FTP download failed: {}", e))?;
            let mut data = Vec::new();
            reader
                .read_to_end(&mut data)
                .map_err(|e| format!("Read error: {}", e))?;
            ftp.finalize_retr_stream(reader)
                .map_err(|e| format!("Transfer finalize error: {}", e))?;
            let _ = ftp.quit();
            Ok((filename, data))
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Download timed out - file may be too large".to_string()),
    }
}

pub async fn download_file_ftp_with_progress(
    host: String,
    remote_path: String,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<(String, Vec<u8>), String> {
    let result = download_file_ftp(host, remote_path, password).await;
    if let Ok(mut g) = progress.lock() {
        if let Some(ref mut p) = *g {
            p.current = 1;
            p.done = true;
        }
    }
    result
}

pub async fn download_file_ftp(
    host: String,
    remote_path: String,
    password: Option<String>,
) -> Result<(String, Vec<u8>), String> {
    log::info!("FTP: Downloading {}", remote_path);

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(60)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            let filename = remote_path.rsplit('/').next().unwrap_or("file").to_string();
            let mut reader = ftp
                .retr_as_stream(&remote_path)
                .map_err(|e| format!("FTP download failed: {}", e))?;
            let mut data = Vec::new();
            reader
                .read_to_end(&mut data)
                .map_err(|e| format!("Read error: {}", e))?;
            ftp.finalize_retr_stream(reader)
                .map_err(|e| format!("Transfer finalize error: {}", e))?;
            let _ = ftp.quit();
            Ok((filename, data))
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP download timed out - device may be offline".to_string()),
    }
}

/// Upload a file into `remote_dir`, creating that directory chain first.
///
/// Like [`upload_file_ftp`] but ensures every segment of `remote_dir` exists
/// (creating missing ones, tolerating existing ones) before the transfer — used
/// by the Assembly64 "send to device" flow to mirror the local
/// `Assembly64/<Category>/` download layout on the device. One connection does
/// the whole job.
pub async fn upload_file_ftp_to_dir(
    host: String,
    local_path: PathBuf,
    remote_dir: String,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<String, String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Cursor;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let data =
                std::fs::read(&local_path).map_err(|e| format!("Cannot read file: {}", e))?;
            let filename = local_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_write_timeout(Some(Duration::from_secs(120)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            // Walk into remote_dir segment by segment from the root, creating any
            // missing level. `cwd` failure on a segment means it doesn't exist
            // yet, so mkdir then descend; an existing segment just cwd's through.
            if remote_dir.starts_with('/') {
                ftp.cwd("/")
                    .map_err(|e| format!("Cannot cd to root: {}", e))?;
            }
            for segment in remote_dir.split('/').filter(|s| !s.is_empty()) {
                if ftp.cwd(segment).is_err() {
                    ftp.mkdir(segment)
                        .map_err(|e| format!("Cannot create '{}': {}", segment, e))?;
                    ftp.cwd(segment)
                        .map_err(|e| format!("Cannot enter '{}': {}", segment, e))?;
                }
            }

            let mut cursor = Cursor::new(data);
            ftp.put_file(&filename, &mut cursor)
                .map_err(|e| format!("FTP upload failed: {}", e))?;
            let _ = ftp.quit();

            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.current = 1;
                    p.done = true;
                }
            }
            Ok(filename)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP upload timed out - device may be offline".to_string()),
    }
}

pub async fn upload_file_ftp(
    host: String,
    local_path: PathBuf,
    remote_dest: String,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<String, String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Cursor;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let data =
                std::fs::read(&local_path).map_err(|e| format!("Cannot read file: {}", e))?;
            let filename = local_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_write_timeout(Some(Duration::from_secs(120)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            let dest_dir = if remote_dest.ends_with('/') {
                remote_dest.as_str()
            } else {
                remote_dest.rsplit_once('/').map(|(d, _)| d).unwrap_or("/")
            };
            ftp.cwd(dest_dir)
                .map_err(|e| format!("Cannot access {}: {}", dest_dir, e))?;

            let mut cursor = Cursor::new(data);
            ftp.put_file(&filename, &mut cursor)
                .map_err(|e| format!("FTP upload failed: {}", e))?;
            let _ = ftp.quit();

            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.current = 1;
                    p.done = true;
                }
            }
            Ok(filename)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP upload timed out - device may be offline".to_string()),
    }
}

pub async fn upload_directory_ftp(
    host: String,
    local_path: PathBuf,
    remote_dest: String,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<String, String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_UPLOAD_DIR_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Cursor;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let total_files = WalkDir::new(&local_path)
                .min_depth(1)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .count();

            if let Ok(mut g) = progress.lock() {
                *g = Some(TransferProgress {
                    current: 0,
                    total: total_files,
                    current_file: String::new(),
                    operation: "Uploading".to_string(),
                    done: false,
                    cancelled: false,
                    started_at: std::time::Instant::now(),
                    bytes_transferred: 0,
                    bytes_total: 0,
                });
            }

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_write_timeout(Some(Duration::from_secs(120)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            let dir_name = local_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| "Invalid directory name".to_string())?;

            let base_remote = if remote_dest.ends_with('/') {
                format!("{}{}", remote_dest, dir_name)
            } else {
                format!("{}/{}", remote_dest, dir_name)
            };

            let mut dirs_created = 0;
            let mut files_uploaded = 0;
            let mut errors: Vec<String> = Vec::new();

            for entry in WalkDir::new(&local_path).min_depth(0) {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        errors.push(format!("Walk error: {}", e));
                        continue;
                    }
                };

                let relative = match entry.path().strip_prefix(&local_path) {
                    Ok(r) => r,
                    Err(_) => continue,
                };

                let remote_path = if relative.as_os_str().is_empty() {
                    base_remote.clone()
                } else {
                    let relative_str = relative.to_string_lossy().replace('\\', "/");
                    format!("{}/{}", base_remote, relative_str)
                };

                if entry.file_type().is_dir() {
                    match ftp.mkdir(&remote_path) {
                        Ok(_) => {
                            dirs_created += 1;
                        }
                        Err(e) => {
                            log::debug!("FTP: mkdir {} (may exist): {}", remote_path, e);
                        }
                    }
                } else if entry.file_type().is_file() {
                    let filename_display = entry
                        .path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if let Ok(mut g) = progress.lock() {
                        if let Some(ref mut p) = *g {
                            p.current_file = filename_display;
                        }
                    }

                    let data = match std::fs::read(entry.path()) {
                        Ok(d) => d,
                        Err(e) => {
                            errors.push(format!("Read {}: {}", entry.path().display(), e));
                            continue;
                        }
                    };

                    let (parent_dir, filename) = if let Some(pos) = remote_path.rfind('/') {
                        (&remote_path[..pos], &remote_path[pos + 1..])
                    } else {
                        ("/", remote_path.as_str())
                    };

                    if let Err(e) = ftp.cwd(parent_dir) {
                        errors.push(format!("CWD {}: {}", parent_dir, e));
                        continue;
                    }

                    let mut cursor = Cursor::new(data);
                    match ftp.put_file(filename, &mut cursor) {
                        Ok(_) => {
                            files_uploaded += 1;
                            if let Ok(mut g) = progress.lock() {
                                if let Some(ref mut p) = *g {
                                    p.current = files_uploaded;
                                }
                            }
                        }
                        Err(e) => {
                            errors.push(format!("Upload {}: {}", filename, e));
                        }
                    }
                }
            }

            let _ = ftp.quit();

            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.done = true;
                }
            }

            let mut msg = format!(
                "Uploaded: {} files, {} directories",
                files_uploaded, dirs_created
            );
            if !errors.is_empty() {
                msg.push_str(&format!(" ({} errors)", errors.len()));
            }
            Ok(msg)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP directory upload timed out - device may be offline".to_string()),
    }
}

pub async fn download_batch_ftp(
    host: String,
    file_paths: Vec<String>,
    dir_paths: Vec<String>,
    local_dest: PathBuf,
    password: Option<String>,
    progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<String, String> {
    let total = file_paths.len() + dir_paths.len();
    if let Ok(mut g) = progress.lock() {
        *g = Some(TransferProgress {
            current: 0,
            total,
            current_file: String::new(),
            operation: "Downloading".to_string(),
            done: false,
            cancelled: false,
            started_at: std::time::Instant::now(),
            bytes_transferred: 0,
            bytes_total: 0,
        });
    }

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_UPLOAD_DIR_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(60)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.transfer_type(suppaftp::types::FileType::Binary)
                .map_err(|e| format!("Failed to set binary mode: {}", e))?;

            let mut files_downloaded = 0;
            let mut dirs_downloaded = 0;
            let mut items_completed = 0;
            let mut errors: Vec<String> = Vec::new();

            for remote_path in &file_paths {
                let filename = remote_path.rsplit('/').next().unwrap_or("file");
                let local_path = local_dest.join(filename);

                if let Ok(mut g) = progress.lock() {
                    if let Some(ref mut p) = *g {
                        p.current_file = filename.to_string();
                    }
                }

                match ftp.retr_as_stream(remote_path) {
                    Ok(mut reader) => {
                        let mut data = Vec::new();
                        if let Err(e) = reader.read_to_end(&mut data) {
                            errors.push(format!("Read {}: {}", filename, e));
                            continue;
                        }
                        if let Err(e) = ftp.finalize_retr_stream(reader) {
                            errors.push(format!("Finalize {}: {}", filename, e));
                            continue;
                        }
                        if let Err(e) = std::fs::write(&local_path, &data) {
                            errors.push(format!("Write {}: {}", filename, e));
                            continue;
                        }
                        files_downloaded += 1;
                    }
                    Err(e) => {
                        errors.push(format!("Download {}: {}", filename, e));
                    }
                }

                items_completed += 1;
                if let Ok(mut g) = progress.lock() {
                    if let Some(ref mut p) = *g {
                        p.current = items_completed;
                    }
                }
            }

            for remote_dir in &dir_paths {
                let dir_name = remote_dir.rsplit('/').next().unwrap_or("dir");
                let local_dir = local_dest.join(dir_name);

                if let Ok(mut g) = progress.lock() {
                    if let Some(ref mut p) = *g {
                        p.current = 0;
                        p.total = 0;
                        p.current_file = format!("{}/", dir_name);
                        p.operation = "Downloading".to_string();
                    }
                }

                match download_directory_recursive(&mut ftp, remote_dir, &local_dir, &progress) {
                    Ok((files, dirs)) => {
                        files_downloaded += files;
                        dirs_downloaded += dirs;
                    }
                    Err(e) => {
                        errors.push(format!("Dir {}: {}", dir_name, e));
                    }
                }
            }

            let _ = ftp.quit();

            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.done = true;
                }
            }

            let mut msg = format!(
                "Downloaded: {} files, {} directories",
                files_downloaded, dirs_downloaded
            );
            if !errors.is_empty() {
                msg.push_str(&format!(" ({} errors)", errors.len()));
            }
            Ok(msg)
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("FTP batch download timed out - device may be offline".to_string()),
    }
}

pub fn download_directory_recursive(
    ftp: &mut suppaftp::FtpStream,
    remote_path: &str,
    local_path: &std::path::Path,
    progress: &Arc<std::sync::Mutex<Option<TransferProgress>>>,
) -> Result<(usize, usize), String> {
    use std::io::Read;

    std::fs::create_dir_all(local_path)
        .map_err(|e| format!("Create dir {}: {}", local_path.display(), e))?;

    let mut files_count = 0;
    let mut dirs_count = 1;

    let entries = ftp
        .list(Some(remote_path))
        .map_err(|e| format!("List {}: {}", remote_path, e))?;

    for entry_line in &entries {
        let parts: Vec<&str> = entry_line.split_whitespace().collect();
        if parts.len() < 9 {
            continue;
        }
        let name = parts[8..].join(" ");
        if name == "." || name == ".." {
            continue;
        }

        let is_dir = entry_line.starts_with('d');
        let child_remote = format!("{}/{}", remote_path.trim_end_matches('/'), name);
        let child_local = local_path.join(&name);

        if is_dir {
            match download_directory_recursive(ftp, &child_remote, &child_local, progress) {
                Ok((f, d)) => {
                    files_count += f;
                    dirs_count += d;
                }
                Err(e) => {
                    log::warn!("Skip dir {}: {}", child_remote, e);
                }
            }
        } else {
            if let Ok(mut g) = progress.lock() {
                if let Some(ref mut p) = *g {
                    p.current_file = name.clone();
                }
            }
            match ftp.retr_as_stream(&child_remote) {
                Ok(mut reader) => {
                    let mut data = Vec::new();
                    if reader.read_to_end(&mut data).is_ok() {
                        let _ = ftp.finalize_retr_stream(reader);
                        if std::fs::write(&child_local, &data).is_ok() {
                            files_count += 1;
                            if let Ok(mut g) = progress.lock() {
                                if let Some(ref mut p) = *g {
                                    p.current += 1;
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Skip file {}: {}", child_remote, e);
                }
            }
        }
    }

    Ok((files_count, dirs_count))
}

pub async fn load_remote_disk_info(
    host: String,
    remote_path: String,
    password: Option<String>,
) -> Result<DiskInfo, String> {
    let (_, data) = download_file_ftp(host, remote_path, password).await?;
    tokio::task::spawn_blocking(move || disk_image::read_disk_info_from_bytes(&data))
        .await
        .map_err(|e| format!("Task error: {}", e))?
}

pub async fn load_remote_content_preview(
    host: String,
    remote_path: String,
    password: Option<String>,
) -> Result<ContentPreview, String> {
    let filename = remote_path
        .rsplit('/')
        .next()
        .unwrap_or("unknown")
        .to_string();
    let (_, data) = download_file_ftp_preview(host, remote_path.clone(), password).await?;

    if crate::file_types::is_text_file(&filename) {
        tokio::task::spawn_blocking(move || {
            let lower = filename.to_lowercase();
            let content = if lower.ends_with(".atxt") {
                crate::petscii::convert_text_file(&data)
            } else {
                match String::from_utf8(data.clone()) {
                    Ok(s) => s,
                    Err(_) => String::from_utf8_lossy(&data).to_string(),
                }
            };
            let line_count = content.lines().count();
            Ok(ContentPreview::Text {
                filename,
                content,
                line_count,
            })
        })
        .await
        .map_err(|e| format!("Task error: {}", e))?
    } else if crate::file_types::is_image_file(&filename) {
        tokio::task::spawn_blocking(move || {
            let img = image::load_from_memory(&data)
                .map_err(|e| format!("Failed to decode image: {}", e))?;
            let width = img.width();
            let height = img.height();
            Ok(ContentPreview::Image {
                filename,
                data,
                width,
                height,
            })
        })
        .await
        .map_err(|e| format!("Task error: {}", e))?
    } else if crate::file_types::is_pdf_file(&filename) {
        crate::pdf_preview::load_pdf_preview_from_bytes_async(data, filename).await
    } else {
        Err("Unsupported file type for preview".to_string())
    }
}

pub fn create_and_upload_disk(
    host: String,
    name: String,
    disk_id: String,
    disk_type: DiskCreateType,
    remote_dest: String,
    password: Option<String>,
) -> Result<String, String> {
    use std::io::Cursor;
    use std::time::Duration;
    use suppaftp::FtpStream;

    let safe_name = name.replace(' ', "_");
    let (ext, data) = match disk_type {
        DiskCreateType::D64 => ("d64", disk_image::build_blank_d64(&name, &disk_id)),
        DiskCreateType::D71 => ("d71", disk_image::build_blank_d71(&name, &disk_id)),
        DiskCreateType::D81 => ("d81", disk_image::build_blank_d81(&name, &disk_id)),
        // The dialog does not offer these without the device create call, so
        // reaching here means a caller bypassed that gate. Say why rather than
        // silently writing some other format.
        DiskCreateType::D64Ext40 | DiskCreateType::Dnp => {
            return Err(format!(
                "{} images are formatted by the device — needs firmware 3.15 or newer",
                disk_type.short_label()
            ))
        }
    };
    let filename = format!("{}.{}", safe_name, ext);
    let remote_path = format!("{}/{}", remote_dest.trim_end_matches('/'), filename);

    let addr = format!("{}:21", host);
    let mut ftp = FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
    ftp.get_ref()
        .set_write_timeout(Some(Duration::from_secs(60)))
        .ok();

    if let Some(ref pwd) = password {
        if !pwd.is_empty() {
            ftp.login("admin", pwd)
                .map_err(|e| format!("FTP login failed: {}", e))?;
        } else {
            ftp.login("anonymous", "anonymous")
                .map_err(|e| format!("FTP login failed: {}", e))?;
        }
    } else {
        ftp.login("anonymous", "anonymous")
            .map_err(|e| format!("FTP login failed: {}", e))?;
    }

    ftp.transfer_type(suppaftp::types::FileType::Binary)
        .map_err(|e| format!("Failed to set binary mode: {}", e))?;

    let dest_dir = remote_dest.trim_end_matches('/');
    ftp.cwd(dest_dir)
        .map_err(|e| format!("Cannot cd to {}: {}", dest_dir, e))?;

    let mut cursor = Cursor::new(data);
    ftp.put_file(&filename, &mut cursor)
        .map_err(|e| format!("FTP upload failed: {}", e))?;

    ftp.quit().ok();
    Ok(remote_path)
}

/// Create a directory on the remote device via FTP.
pub async fn mkdir_ftp(
    host: String,
    remote_path: String,
    password: Option<String>,
) -> Result<String, String> {
    log::info!("FTP: Creating directory {}", remote_path);

    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(FTP_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            use std::time::Duration;
            use suppaftp::FtpStream;

            let addr = format!("{}:21", host);
            let mut ftp =
                FtpStream::connect(&addr).map_err(|e| format!("FTP connect failed: {}", e))?;
            ftp.get_ref()
                .set_read_timeout(Some(Duration::from_secs(15)))
                .ok();

            if let Some(ref pwd) = password {
                if !pwd.is_empty() {
                    ftp.login("admin", pwd)
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                } else {
                    ftp.login("anonymous", "anonymous")
                        .map_err(|e| format!("FTP login failed: {}", e))?;
                }
            } else {
                ftp.login("anonymous", "anonymous")
                    .map_err(|e| format!("FTP login failed: {}", e))?;
            }

            ftp.mkdir(&remote_path)
                .map_err(|e| format!("MkDir failed: {}", e))?;

            let _ = ftp.quit();
            let dir_name = remote_path.rsplit('/').next().unwrap_or(&remote_path);
            Ok(format!("Created directory: {}", dir_name))
        }),
    )
    .await;

    match result {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("MkDir timed out".to_string()),
    }
}

#[cfg(test)]
mod disk_format_tests {
    use super::*;

    /// The dialog builds its format buttons from `ALL`, so a variant missing
    /// from the list would be unreachable in the UI while still compiling.
    #[test]
    fn every_format_is_offered_and_has_an_extension() {
        assert_eq!(DiskCreateType::ALL.len(), 5);
        for kind in DiskCreateType::ALL {
            assert!(!kind.short_label().is_empty());
            assert!(!kind.extension().is_empty());
            // Display carries the size, which the dialog shows next to the
            // buttons; without it the choice says nothing about what it makes.
            let shown = kind.to_string();
            assert!(
                shown.contains("KB") || shown.contains("per track"),
                "{kind:?} displays as {shown:?} with no size"
            );
        }
    }

    /// A 40-track D64 keeps the `.d64` extension — the track count lives in the
    /// BAM, not the filename, so the two D64 choices must not diverge here.
    #[test]
    fn both_d64_variants_keep_the_d64_extension() {
        assert_eq!(DiskCreateType::D64.extension(), "d64");
        assert_eq!(DiskCreateType::D64Ext40.extension(), "d64");
        assert_eq!(DiskCreateType::Dnp.extension(), "dnp");
    }

    /// Exactly the two formats with no local builder need the device, and only
    /// the DNP is sized by a track count the dialog has to ask for.
    #[test]
    fn device_only_formats_are_the_ones_without_a_local_builder() {
        assert!(DiskCreateType::D64Ext40.needs_device_format());
        assert!(DiskCreateType::Dnp.needs_device_format());
        for kind in [
            DiskCreateType::D64,
            DiskCreateType::D71,
            DiskCreateType::D81,
        ] {
            assert!(!kind.needs_device_format(), "{kind:?} builds locally");
            assert!(!kind.takes_track_count(), "{kind:?} is a fixed size");
        }
        assert!(DiskCreateType::Dnp.takes_track_count());
        assert!(
            !DiskCreateType::D64Ext40.takes_track_count(),
            "40 is part of the choice, not a field to fill in"
        );
    }

    /// Reaching the local builder with a device-only format means a caller got
    /// past the dialog's gate; it has to say so rather than write some other
    /// format under the requested name.
    #[test]
    fn the_local_builder_refuses_device_only_formats() {
        for kind in [DiskCreateType::D64Ext40, DiskCreateType::Dnp] {
            let err = create_and_upload_disk(
                // Unroutable on purpose: the refusal must come before any
                // network work, so this address is never contacted.
                "192.0.2.1".to_string(),
                "TEST".to_string(),
                "01 2A".to_string(),
                kind,
                "/Usb0".to_string(),
                None,
            )
            .expect_err("a device-only format has no local builder");
            assert!(err.contains("formatted by the device"), "got {err:?}");
            assert!(err.contains("3.15"), "got {err:?}");
        }
    }
}

#[cfg(test)]
mod dnp_size_tests {
    use super::*;

    /// `tracks` is required for a DNP and the firmware has no default, so the
    /// field has to be validated here rather than relayed as a 400.
    #[test]
    fn track_counts_outside_the_format_are_refused() {
        assert_eq!(parse_dnp_tracks("16"), Ok(16));
        assert_eq!(parse_dnp_tracks(" 255 "), Ok(255));
        assert_eq!(parse_dnp_tracks("1"), Ok(1));

        for bad in ["0", "256", "1000"] {
            let err = parse_dnp_tracks(bad).expect_err("value is out of range");
            assert!(err.contains("1–255"), "got {err:?}");
        }
    }

    #[test]
    fn unparseable_entries_say_so() {
        let empty = parse_dnp_tracks("   ").expect_err("empty is not a count");
        assert!(
            empty.contains("1") && empty.contains("255"),
            "got {empty:?}"
        );

        let garbage = parse_dnp_tracks("sixteen").expect_err("not a number");
        assert!(garbage.contains("sixteen"), "got {garbage:?}");
    }

    /// A track is 256 sectors of 256 bytes — 64 KB. The label is the only place
    /// the user sees how big the partition will actually be.
    #[test]
    fn size_label_follows_64k_tracks() {
        assert_eq!(dnp_size_label(1), "64 KB");
        assert_eq!(dnp_size_label(15), "960 KB");
        assert_eq!(dnp_size_label(16), "1.0 MB");
        assert_eq!(dnp_size_label(255), "15.9 MB");
    }
}
