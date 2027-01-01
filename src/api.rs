// Ultimate64 REST API client

use crate::device_error::DeviceError;
use crate::net_utils::{run_blocking, REST_RUN_TIMEOUT_SECS, REST_TIMEOUT_SECS};
use crate::remote_device::RemoteDevice;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

/// Run a PRG file from the Ultimate64 filesystem
/// PUT /v1/runners:run_prg?file=<path>
pub async fn run_prg(
    host: &str,
    file_path: &str,
    password: Option<String>,
) -> Result<String, String> {
    run_file(host, file_path, "run_prg", password).await
}

/// Run a CRT file from the Ultimate64 filesystem  
/// PUT /v1/runners:run_crt?file=<path>
pub async fn run_crt(
    host: &str,
    file_path: &str,
    password: Option<String>,
) -> Result<String, String> {
    run_file(host, file_path, "run_crt", password).await
}

/// Play a SID file from the Ultimate64 filesystem
/// PUT /v1/runners:sidplay?file=<path>
pub async fn sidplay(
    host: &str,
    file_path: &str,
    password: Option<String>,
) -> Result<String, String> {
    run_file(host, file_path, "sidplay", password).await
}

/// Play a MOD file from the Ultimate64 filesystem
/// PUT /v1/runners:modplay?file=<path>
pub async fn modplay(
    host: &str,
    file_path: &str,
    password: Option<String>,
) -> Result<String, String> {
    run_file(host, file_path, "modplay", password).await
}

/// Generic runner function for Ultimate64 API
async fn run_file(
    host: &str,
    file_path: &str,
    runner: &str,
    password: Option<String>,
) -> Result<String, String> {
    let url = format!("http://{}:80/v1/runners:{}", host, runner);
    log::info!("API: {} -> {}", runner, file_path);

    // Runners hold the response until the device finishes resetting and
    // DMA-loading (~8 s measured) — the ordinary 5 s cap reported successful
    // loads as "device may be offline". See REST_RUN_TIMEOUT_SECS.
    let client = crate::net_utils::build_device_client(REST_RUN_TIMEOUT_SECS)?;
    let request = crate::net_utils::with_password(
        client.put(&url).query(&[("file", file_path)]),
        password.as_deref(),
    );
    crate::net_utils::device_send(request).await?;

    let filename = file_path.rsplit('/').next().unwrap_or(file_path);
    Ok(format!("{}: {}", runner_description(runner), filename))
}

fn runner_description(runner: &str) -> &'static str {
    match runner {
        "run_prg" => "Running",
        "run_crt" => "Started",
        "sidplay" => "Playing SID",
        "modplay" => "Playing MOD",
        _ => "Executed",
    }
}

/// Mount a disk image on the Ultimate64 (for files already on the device)
/// PUT /v1/drives/<drive>:mount?image=<path>&mode=<mode>
pub async fn mount_disk(
    host: &str,
    file_path: &str,
    drive: &str,
    mode: &str,
    password: Option<String>,
) -> Result<String, String> {
    let url = format!("http://{}:80/v1/drives/{}:mount", host, drive);
    log::info!("API: mount {} to drive {} ({})", file_path, drive, mode);

    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let request = crate::net_utils::with_password(
        client
            .put(&url)
            .query(&[("image", file_path), ("mode", mode)]),
        password.as_deref(),
    );
    crate::net_utils::device_send(request).await?;

    let filename = file_path.rsplit('/').next().unwrap_or(file_path);
    Ok(format!("Mounted: {}", filename))
}

/// Boot a disk that is already mounted.
///
/// Normally this is [`crate::run_ops::boot_mounted_disk`] — DMA-load the disk's
/// first PRG and let BASIC `RUN` it, else type `LOAD"*",8,1`.
///
/// Some disks defeat that, and demo disks especially. Two things go wrong:
///
/// * **The directory lies.** Decorative entries point at the directory track
///   itself, so `LOAD"*"` takes the BAM as a program — load address `$0042` —
///   and writes over zero page and the stack until the machine hangs. A real
///   C64 hangs the same way; the disk was never launchable that way.
///   [`extract_first_prg`](crate::disk_image::extract_first_prg) skips entries
///   that cannot hold file data, which is only possible because we parse the
///   image ourselves rather than asking the drive.
/// * **The program is too big for `RUN`.** A payload loading at `$0801` and
///   running past `$A000` sits under BASIC ROM; `RUN` returns silently to
///   `READY.` Entering at the stub's `SYS` address instead is the only way in,
///   which is what `dma_jump` does.
///
/// The jump path is used *only* when BASIC could not have run the program
/// anyway, so ordinary disks keep the behaviour they already had.
async fn boot_mounted(
    host: &str,
    password: Option<String>,
    device_num: &str,
    image: Option<Vec<u8>>,
    filename: &str,
    connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
) -> Result<String, String> {
    if let Some(bytes) = image.as_deref() {
        if let Some((name, prg)) = crate::disk_image::extract_first_prg(bytes) {
            if let Some(entry) = crate::disk_image::entry_point(&prg) {
                log::info!(
                    "boot: {:?} loads at ${:04X} ({} bytes) — BASIC RUN cannot start it, \
                     jumping to ${:04X}",
                    name,
                    u16::from_le_bytes([prg[0], prg[1]]),
                    prg.len() - 2,
                    entry
                );
                if crate::port64::write_dma_jump(host.to_string(), password.clone(), entry, prg)
                    .await
                    .is_ok()
                {
                    return Ok(format!("Loading {} — watch the C64", filename));
                }
                log::info!("boot: port-64 jump unavailable — falling back");
            }
        }
    }

    // A disk whose directory is readable but holds nothing loadable has nothing
    // to boot — the side-B disk of a two-part demo is the usual case. Falling
    // through to the keyboard `LOAD"*"` would make the drive hand back the BAM
    // as a program at $0042 and hang the C64, so decline instead. The disk stays
    // mounted, which is what is wanted when the other side asks you to flip.
    if let Some(bytes) = image.as_deref() {
        if crate::disk_image::has_loadable_entry(bytes) == Some(false) {
            log::info!("boot: {} has no loadable entry — mounted only", filename);
            return Ok(format!(
                "Mounted {} — no bootable program on this disk",
                filename
            ));
        }
    }

    let Some(conn) = connection else {
        return Ok(format!(
            "Mounted: {} (no connection for auto-run)",
            filename
        ));
    };
    let device = device_num.to_string();
    let name = filename.to_string();
    run_blocking(REST_RUN_TIMEOUT_SECS, "Disk boot", move || {
        let c = conn.lock().unwrap();
        crate::run_ops::boot_mounted_disk(&*c, &device, image.as_deref())?;
        Ok(format!("Loading {} — watch the C64", name))
    })
    .await
}

/// Mount a disk image and boot it.
///
/// Mounting uses the port-64 `CMD_MOUNT_IMG` for `.d64` on drive A (fast), or
/// REST otherwise. Booting is always [`crate::run_ops::boot_mounted_disk`] —
/// DMA-load the disk's first PRG, else type `LOAD"*",8,1` + `RUN`.
///
/// Note the firmware's `CMD_RUN_IMG` is deliberately *not* used: it mounts and
/// resets but never loads, leaving the machine at the BASIC banner.
pub async fn run_disk(
    host: &str,
    file_path: &str,
    drive: &str,
    password: Option<String>,
    connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
) -> Result<String, String> {
    let device_num = if drive == "a" { "8" } else { "9" };
    let filename = file_path
        .rsplit('/')
        .next()
        .unwrap_or(file_path)
        .to_string();
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    log::info!(
        "API: run_disk {} on drive {} (device {})",
        filename,
        drive,
        device_num
    );

    // Fetch the image bytes once — needed for the native port-64 boot and as the
    // DMA source for the REST fallback. Best-effort.
    let image = crate::ftp_ops::download_file_ftp_preview(
        host.to_string(),
        file_path.to_string(),
        password.clone(),
    )
    .await
    .ok()
    .map(|(_, bytes)| bytes);

    // Mount over port 64 when possible — it uploads a 175 KB image in about a
    // tenth of a second — but *only* to mount. The firmware's `CMD_RUN_IMG`
    // reads as if it would do the whole job, and this code used to prefer it,
    // but measured on hardware it mounts, resets, and then leaves the C64 at
    // the BASIC banner indefinitely (90 s observed) without ever loading.
    // Every `.d64` silently failed to start while the app reported success.
    // Booting is done below, by the path that actually works.
    let mut mounted = false;
    if drive == "a" && ext == "d64" {
        if let Some(bytes) = &image {
            if crate::port64::mount_disk_image(host.to_string(), password.clone(), bytes.clone())
                .await
                .is_ok()
            {
                log::info!("run_disk: mounted via port-64 CMD_MOUNT_IMG");
                mounted = true;
            } else {
                log::info!("run_disk: port-64 unavailable — mounting over REST");
            }
        }
    }
    if !mounted {
        mount_disk(host, file_path, drive, "readonly", password.clone()).await?;
    }
    boot_mounted(host, password, device_num, image, &filename, connection).await
}

/// Run a *local* disk image — the local-file equivalent of [`run_disk`]. Used by
/// Game Mode. Uploads and mounts over port 64 for `.d64` on drive A, else over
/// REST, then boots. `host` is the device IP (no scheme).
pub async fn run_local_disk_async(
    host: &str,
    local_path: &Path,
    drive: &str,
    password: Option<&str>,
    connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
) -> Result<String, String> {
    let filename = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("disk")
        .to_string();
    let ext = local_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Read the image bytes: the native port-64 boot uploads them, and the REST
    // fallback uses them as the DMA source.
    let image = tokio::fs::read(local_path).await.ok();

    // Mount over port 64 when possible (fast), then boot below. See `run_disk`:
    // `CMD_RUN_IMG` mounts and resets but never boots, so it must not be used
    // as the launch mechanism.
    let mut mounted = false;
    if drive == "a" && ext == "d64" {
        if let Some(bytes) = &image {
            if crate::port64::mount_disk_image(
                host.to_string(),
                password.map(str::to_string),
                bytes.clone(),
            )
            .await
            .is_ok()
            {
                log::info!("run_local_disk: mounted via port-64 CMD_MOUNT_IMG");
                mounted = true;
            } else {
                log::info!("run_local_disk: port-64 unavailable — uploading over REST");
            }
        }
    }
    if !mounted {
        // The REST client needs the scheme; the device IP is `host`.
        upload_mount_disk_async(
            &format!("http://{}", host),
            local_path,
            drive,
            "readonly",
            password,
        )
        .await?;
    }

    let device_num = if drive == "a" { "8" } else { "9" };
    boot_mounted(
        host,
        password.map(str::to_string),
        device_num,
        image,
        &filename,
        connection,
    )
    .await
}

// ─────────────────────────────────────────────────────────────────
//  Memory read/write operations (via ultimate64 crate)
// ─────────────────────────────────────────────────────────────────

/// Maximum bytes per REST write chunk (mirrors the C++ SOCKET_BUFFER_SIZE guard).
const RAW_CHUNK: usize = 256;

/// Maximum bytes per single memory read request. Stays well under u16::MAX
/// so the underlying `read_mem(u16, u16)` call from the ultimate64 crate
/// never overflows, and keeps each round-trip's response size predictable.
const READ_CHUNK: usize = 0x8000; // 32 KB

pub async fn read_memory_async(
    connection: Arc<Mutex<dyn RemoteDevice>>,
    address: u16,
    length: u32,
) -> Result<Vec<u8>, String> {
    if length == 0 {
        return Ok(Vec::new());
    }

    // Single u16-fit read fast-path — no extra round-trip overhead and
    // matches what the editor used to do before u32-widening.
    if length <= u16::MAX as u32 {
        return read_chunk(connection, address, length as u16).await;
    }

    // Larger reads (specifically `length == 65536`) need to be split: the
    // ultimate64 crate's read_mem signature is `(u16, u16)` so it can't
    // express 65536 directly. Walk the address space in 32 KB chunks; the
    // C64 wraps modulo 65536 so an oversized read will safely loop back to
    // earlier addresses if the user did something exotic.
    let mut out = Vec::with_capacity(length as usize);
    let mut remaining = length;
    let mut cursor = address;
    while remaining > 0 {
        let take = remaining.min(READ_CHUNK as u32) as u16;
        let bytes = read_chunk(connection.clone(), cursor, take).await?;
        out.extend_from_slice(&bytes);
        cursor = cursor.wrapping_add(take);
        remaining -= take as u32;
    }
    Ok(out)
}

async fn read_chunk(
    connection: Arc<Mutex<dyn RemoteDevice>>,
    address: u16,
    length: u16,
) -> Result<Vec<u8>, String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(REST_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            let conn = connection.lock().unwrap();
            conn.read_mem(address, length)
                .map_err(|e| format!("Read failed: {}", e))
        }),
    )
    .await;
    match result {
        Ok(Ok(data)) => data,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Read timed out — device may be offline".to_string()),
    }
}

pub async fn write_byte_async(
    connection: Arc<Mutex<dyn RemoteDevice>>,
    address: u16,
    value: u8,
) -> Result<(), String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(REST_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            let conn = connection.lock().unwrap();
            conn.write_mem(address, &[value])
                .map_err(|e| format!("Write failed: {}", e))
        }),
    )
    .await;
    match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Write timed out — device may be offline".to_string()),
    }
}

pub async fn fill_memory_async(
    connection: Arc<Mutex<dyn RemoteDevice>>,
    address: u16,
    length: u32,
    value: u8,
) -> Result<(), String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(REST_TIMEOUT_SECS * 2),
        tokio::task::spawn_blocking(move || {
            let conn = connection.lock().unwrap();
            let fill_data: Vec<u8> = vec![value; RAW_CHUNK];
            // Walk in u32 to support length == 65536 (full address space).
            // The device address itself stays u16; `wrapping_add` matches
            // C64 semantics where memory wraps at the 64 KB boundary.
            let mut offset: u32 = 0;
            while offset < length {
                let remaining = (length - offset) as usize;
                let write_size = remaining.min(RAW_CHUNK);
                let current_addr = address.wrapping_add(offset as u16);
                conn.write_mem(current_addr, &fill_data[..write_size])
                    .map_err(|e| format!("Fill failed at ${:04X}: {}", current_addr, e))?;
                offset += write_size as u32;
            }
            Ok(())
        }),
    )
    .await;
    match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Fill timed out — device may be offline".to_string()),
    }
}

pub async fn write_memory_async(
    connection: Arc<Mutex<dyn RemoteDevice>>,
    address: u16,
    data: Vec<u8>,
) -> Result<(), String> {
    let result = tokio::time::timeout(
        tokio::time::Duration::from_secs(REST_TIMEOUT_SECS * 4),
        tokio::task::spawn_blocking(move || {
            let conn = connection.lock().unwrap();
            let mut offset = 0usize;
            while offset < data.len() {
                let write_size = (data.len() - offset).min(RAW_CHUNK);
                let current_addr = address.wrapping_add(offset as u16);
                conn.write_mem(current_addr, &data[offset..offset + write_size])
                    .map_err(|e| format!("Write failed at ${:04X}: {}", current_addr, e))?;
                offset += write_size;
            }
            Ok(())
        }),
    )
    .await;
    match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("Task error: {}", e)),
        Err(_) => Err("Write timed out — device may be offline".to_string()),
    }
}

// ─────────────────────────────────────────────────────────────────
//  Pool-free async REST helpers (for profile apply)
//
//  The ultimate64 crate's Rest struct uses a default reqwest Client with
//  connection pooling enabled. The Ultimate's embedded HTTP server always
//  closes connections (Connection: close), so reused idle sockets are dead
//  — which surfaces as "Connection reset by peer" / "Empty reply from server"
//  during profile apply.
//
//  These helpers use build_device_client() which disables the pool.
//  `host` in these helpers is a URL including scheme (e.g. "http://10.0.0.139").
// ─────────────────────────────────────────────────────────────────

pub async fn reset_machine_async(host: &str, password: Option<&str>) -> Result<(), String> {
    let url = format!("{}/v1/machine:reset", host);
    let client = crate::net_utils::build_device_client(5)?;
    let req = crate::net_utils::with_password(client.put(&url), password);
    crate::net_utils::device_send(req).await?;
    Ok(())
}

pub async fn reboot_machine_async(host: &str, password: Option<&str>) -> Result<(), String> {
    let url = format!("{}/v1/machine:reboot", host);
    let client = crate::net_utils::build_device_client(10)?;
    let req = crate::net_utils::with_password(client.put(&url), password);
    // Connection drop during reboot is expected — treat network errors as success.
    match req.send().await {
        Ok(_) => Ok(()),
        Err(e) => {
            let s = e.to_string().to_lowercase();
            if s.contains("connection")
                || s.contains("reset")
                || s.contains("broken")
                || s.contains("eof")
            {
                Ok(())
            } else {
                Err(format!("Reboot failed: {}", e))
            }
        }
    }
}

/// Single writemem POST.
async fn writemem_once(
    host: &str,
    address: u16,
    data: Vec<u8>,
    password: Option<&str>,
) -> Result<(), DeviceError> {
    let url = format!("{}/v1/machine:writemem?address={:x}", host, address);
    let client = crate::net_utils::build_device_client(5).map_err(DeviceError::Build)?;
    let req = crate::net_utils::with_password(
        client
            .post(&url)
            .header("Content-Type", "application/octet-stream")
            .body(data),
        password,
    );
    crate::net_utils::device_send(req).await?;
    Ok(())
}

/// writemem with retries on transient errors (DMA contention, cart activity).
pub async fn writemem_async(
    host: &str,
    address: u16,
    data: Vec<u8>,
    password: Option<&str>,
) -> Result<(), String> {
    let mut last_err: Option<DeviceError> = None;
    for attempt in 0..4 {
        if attempt > 0 {
            let delay = 500 + 500 * attempt as u64;
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            log::debug!("writemem retry {} at 0x{:x}", attempt, address);
        }
        match writemem_once(host, address, data.clone(), password).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                if !e.is_transient() {
                    return Err(e.to_string());
                }
                last_err = Some(e);
            }
        }
    }
    Err(format!(
        "writemem 0x{:x} failed after 4 attempts: {}",
        address,
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Type text via the keyboard buffer — mirrors ultimate64::Rest::type_text
/// but uses pool-free writes.
pub async fn type_text_async(host: &str, text: &str, password: Option<&str>) -> Result<(), String> {
    const KEYBOARD_LSTX: u16 = 0xc5;
    const KEYBOARD_NDX: u16 = 0xc6;
    const KEYBOARD_BUFFER: u16 = 0x277;

    let petscii: Vec<u8> = text
        .chars()
        .map(|c| ultimate64::petscii::Petscii::from_str_lossy(&c.to_string())[0])
        .collect();

    for chunk in petscii.chunks(10) {
        writemem_async(host, KEYBOARD_LSTX, vec![0, 0], password).await?;
        writemem_async(host, KEYBOARD_BUFFER, chunk.to_vec(), password).await?;
        writemem_async(host, KEYBOARD_NDX, vec![chunk.len() as u8], password).await?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Ok(())
}

/// Upload and mount a local disk image via multipart POST.
pub async fn upload_mount_disk_async(
    host: &str,
    local_path: &Path,
    drive: &str,
    mode: &str,
    password: Option<&str>,
) -> Result<(), String> {
    let ext = local_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_lowercase())
        .ok_or_else(|| "Missing disk image extension".to_string())?;
    let disktype = match ext.as_str() {
        "d64" | "d71" | "d81" | "g64" | "g71" => ext.as_str(),
        _ => return Err(format!("Unsupported disk image type: {}", ext)),
    };
    let file_name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("disk")
        .to_string();
    let bytes = tokio::fs::read(local_path)
        .await
        .map_err(|e| format!("Read {}: {}", local_path.display(), e))?;

    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes).file_name(file_name),
        )
        .text("mode", mode.to_string())
        .text("type", disktype.to_string());

    let url = format!("{}/v1/drives/{}:mount", host, drive);
    let client = crate::net_utils::build_device_client(60)?;
    let req = crate::net_utils::with_password(client.post(&url).multipart(form), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("Upload+mount failed: {}", e))?;
    Ok(())
}

/// Upload bytes to a runner endpoint (run_crt, run_prg, sidplay).
/// Remove the disk image currently mounted on the specified drive.
///
/// `drive` is `"a"` or `"b"`. Maps to the device's
/// `PUT /v1/drives/<drive>:remove` endpoint. The call is idempotent — an
/// empty drive returns 200 OK without error, so callers can always-fire it
/// to "ensure empty" without checking first.
pub async fn unmount_disk_async(
    host: &str,
    drive: &str,
    password: Option<&str>,
) -> Result<(), String> {
    let url = format!("{}/v1/drives/{}:remove", host, drive);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.put(&url), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("unmount Drive {}: {}", drive.to_uppercase(), e))?;
    Ok(())
}

pub async fn upload_runner_async(
    host: &str,
    runner: &str,
    data: Vec<u8>,
    password: Option<&str>,
) -> Result<(), String> {
    let url = format!("{}/v1/runners:{}", host, runner);
    let client = crate::net_utils::build_device_client(60)?;
    let req = crate::net_utils::with_password(
        client
            .post(&url)
            .header("Content-Type", "application/octet-stream")
            .body(data),
        password,
    );
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("{}: {}", runner, e))?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────────
//  Drive control (mode / power / reset). `host` includes the scheme,
//  e.g. "http://10.0.0.139"; `drive` is "a" or "b".
// ─────────────────────────────────────────────────────────────────

/// Switch a drive's emulated hardware type live.
/// `mode` is one of "1541", "1571", "1581".
/// PUT /v1/drives/<drive>:set_mode?mode=<mode>
pub async fn set_drive_mode_async(
    host: &str,
    drive: &str,
    mode: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}/v1/drives/{}:set_mode", host, drive);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.put(&url).query(&[("mode", mode)]), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("Drive {} set mode: {}", drive.to_uppercase(), e))?;
    Ok(format!("Drive {} → {}", drive.to_uppercase(), mode))
}

/// Power a drive on or off.
/// PUT /v1/drives/<drive>:on | :off
pub async fn drive_power_async(
    host: &str,
    drive: &str,
    on: bool,
    password: Option<&str>,
) -> Result<String, String> {
    let action = if on { "on" } else { "off" };
    let url = format!("{}/v1/drives/{}:{}", host, drive, action);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.put(&url), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("Drive {} power {}: {}", drive.to_uppercase(), action, e))?;
    Ok(format!("Drive {} powered {}", drive.to_uppercase(), action))
}

/// Reset a drive.
/// PUT /v1/drives/<drive>:reset
pub async fn drive_reset_async(
    host: &str,
    drive: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}/v1/drives/{}:reset", host, drive);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.put(&url), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("Drive {} reset: {}", drive.to_uppercase(), e))?;
    Ok(format!("Drive {} reset", drive.to_uppercase()))
}

/// Load a PRG into C64 memory *without* running it.
/// PUT /v1/runners:load_prg?file=<path>
pub async fn load_prg_async(
    host: &str,
    file_path: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}/v1/runners:load_prg", host);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req =
        crate::net_utils::with_password(client.put(&url).query(&[("file", file_path)]), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("load_prg: {}", e))?;
    let filename = file_path.rsplit('/').next().unwrap_or(file_path);
    Ok(format!("Loaded: {}", filename))
}

/// Read the debug register ($D7FF, Ultimate 64-class hardware only).
/// GET /v1/machine:debugreg → `{"value": "1F", "errors": []}`.
pub async fn read_debugreg_async(host: &str, password: Option<&str>) -> Result<u8, String> {
    let url = format!("{}/v1/machine:debugreg", host);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.get(&url), password);
    let resp = crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("debugreg read: {}", e))?;
    let body = resp
        .text()
        .await
        .map_err(|e| format!("debugreg read body: {}", e))?;
    parse_debugreg_value(&body)
        .ok_or_else(|| format!("debugreg: could not parse value from '{}'", body.trim()))
}

/// Write the debug register ($D7FF, U64 only).
/// PUT /v1/machine:debugreg?value=<hex>
pub async fn write_debugreg_async(
    host: &str,
    value: u8,
    password: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}/v1/machine:debugreg", host);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS)?;
    let value_str = format!("{:02x}", value);
    let req = crate::net_utils::with_password(
        client.put(&url).query(&[("value", value_str.as_str())]),
        password,
    );
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| format!("debugreg write: {}", e))?;
    Ok(format!("Debug register = ${:02X}", value))
}

/// The documented answer to `GET /v1/machine:debugreg`.
#[derive(serde::Deserialize)]
struct DebugRegisterResponse {
    value: String,
}

/// Parse a debug-register value returned by the device.
///
/// The documented shape is tried first and read as **hexadecimal**: the API
/// returns the register as two hex digits in a JSON string, so `"10"` is 16,
/// not ten. The older heuristic below guessed at the format before the API was
/// documented; it reads bare numbers as decimal and cannot find the value in
/// the real multi-field response at all, so it is kept only as a fallback for
/// bodies that are not the documented JSON.
fn parse_debugreg_value(body: &str) -> Option<u8> {
    if let Ok(doc) = serde_json::from_str::<DebugRegisterResponse>(body) {
        return u8::from_str_radix(doc.value.trim(), 16).ok();
    }
    let mut s = body.trim();
    // Pull a value out of a trivial `"value": 123` shape if present.
    if let Some(pos) = s.find(':') {
        if s.contains('{') || s.contains("value") {
            s = s[pos + 1..]
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != 'x' && c != '$');
        }
    }
    let s = s.trim();
    let parsed = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("$")) {
        u32::from_str_radix(hex.trim(), 16).ok()
    } else {
        // Try decimal first, then fall back to hex for bare hex like "ff".
        s.parse::<u32>()
            .ok()
            .or_else(|| u32::from_str_radix(s, 16).ok())
    };
    parsed.map(|v| (v & 0xff) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_debugreg_decimal() {
        assert_eq!(parse_debugreg_value("255"), Some(255));
        assert_eq!(parse_debugreg_value(" 16 "), Some(16));
    }

    #[test]
    fn parse_debugreg_hex_prefixes() {
        assert_eq!(parse_debugreg_value("0xff"), Some(0xff));
        assert_eq!(parse_debugreg_value("$1A"), Some(0x1a));
    }

    #[test]
    fn parse_debugreg_json_fragment() {
        assert_eq!(parse_debugreg_value("{\"value\": 42}"), Some(42));
    }

    /// The body exactly as a C64 Ultimate on firmware 1.2.1 sends it. The
    /// value sits ahead of an `errors` array, which the old heuristic could
    /// not see past — every real read failed to parse.
    #[test]
    fn parse_debugreg_reads_the_response_the_device_actually_sends() {
        let body = "{ \n  \"value\" : \"00\",\n  \"errors\" : [  ]\n}";
        assert_eq!(parse_debugreg_value(body), Some(0x00));
    }

    /// The documented value is two hex digits. Digits-only values are the
    /// trap: "10" must be $10, not ten.
    #[test]
    fn parse_debugreg_reads_the_documented_value_as_hex() {
        assert_eq!(
            parse_debugreg_value(r#"{"value":"10","errors":[]}"#),
            Some(0x10)
        );
        assert_eq!(
            parse_debugreg_value(r#"{"value":"1F","errors":[]}"#),
            Some(0x1f)
        );
        assert_eq!(parse_debugreg_value(r#"{"value":"zz","errors":[]}"#), None);
    }

    #[test]
    fn parse_debugreg_rejects_garbage() {
        assert_eq!(parse_debugreg_value("hello"), None);
    }

    // ── Mock-backed tests of the async device helpers ────────────────────
    // These were impossible before the RemoteDevice trait: the connection was
    // a concrete `ultimate64::Rest` that could only talk to a real device.
    use crate::remote_device::mock::MockDevice;
    use std::sync::Mutex;

    #[tokio::test]
    async fn read_memory_small_reads_in_one_chunk() {
        let mock = MockDevice::new();
        let probe = mock.clone(); // shares recorders
        let conn: Arc<Mutex<dyn crate::remote_device::RemoteDevice>> = Arc::new(Mutex::new(mock));

        let bytes = read_memory_async(conn, 0x0400, 256).await.unwrap();

        assert_eq!(bytes.len(), 256);
        assert_eq!(probe.reads(), vec![(0x0400, 256)]); // single round-trip
    }

    #[tokio::test]
    async fn read_memory_large_splits_into_32k_chunks() {
        let mock = MockDevice::new();
        let probe = mock.clone();
        let conn: Arc<Mutex<dyn crate::remote_device::RemoteDevice>> = Arc::new(Mutex::new(mock));

        // 64 KiB can't be expressed as a single u16 length → must split.
        let bytes = read_memory_async(conn, 0, 65_536).await.unwrap();

        assert_eq!(bytes.len(), 65_536);
        assert_eq!(probe.reads(), vec![(0, 0x8000), (0x8000, 0x8000)]);
    }

    #[tokio::test]
    async fn write_byte_forwards_to_write_mem() {
        let mock = MockDevice::new();
        let probe = mock.clone();
        let conn: Arc<Mutex<dyn crate::remote_device::RemoteDevice>> = Arc::new(Mutex::new(mock));

        write_byte_async(conn, 0x02, 0x7F).await.unwrap();

        assert_eq!(probe.writes(), vec![(0x02, vec![0x7F])]);
    }

    #[tokio::test]
    async fn read_memory_surfaces_device_failure() {
        let conn: Arc<Mutex<dyn crate::remote_device::RemoteDevice>> =
            Arc::new(Mutex::new(MockDevice::failing()));
        assert!(read_memory_async(conn, 0, 16).await.is_err());
    }
}

/// Read the device's interface MAC addresses from `/v1/info`.
///
/// Returns `None` when the firmware predates these fields, so callers can tell
/// "this device cannot answer" apart from "this device has no Wi-Fi".
pub async fn device_macs(
    host: &str,
    password: Option<&str>,
) -> Option<(Option<String>, Option<String>)> {
    let url = format!("http://{}/v1/info", host);
    let client = crate::net_utils::build_device_client(REST_TIMEOUT_SECS).ok()?;
    let req = crate::net_utils::with_password(client.get(&url), password);
    let body = req.send().await.ok()?.text().await.ok()?;
    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let eth = json
        .get("ethernet_mac")
        .and_then(|v| v.as_str())
        .map(String::from);
    let wifi = json
        .get("wifi_mac")
        .and_then(|v| v.as_str())
        .map(String::from);
    if eth.is_none() && wifi.is_none() {
        return None;
    }
    Some((eth, wifi))
}

// ─────────────────────────────────────────────────────────────────
//  Drive ROM loading  (PUT/POST /v1/drives/{drive}:load_rom)
// ─────────────────────────────────────────────────────────────────

/// The two image sizes the firmware accepts for a drive ROM.
///
/// `C1541::load_dos_from_file` reads the image into the drive's ROM window and
/// resets the drive into it. A 16 KB image is mirrored into the upper half; a
/// 32 KB image is what a patched or extended DOS (JiffyDOS, SpeedDOS, Dolphin)
/// needs.
///
/// Checking this locally is not politeness, it is the only guard there is. The
/// firmware writes whatever it read into the ROM window and calls
/// `drive_reset(1)` *before* it checks the length, and only then returns
/// `412 Drive ROM is invalid` — so a wrong-sized image leaves the drive running
/// a half-image that a reload or a reboot has to clear. Refusing the file here
/// means the request is never made.
pub const DRIVE_ROM_SIZES: [usize; 2] = [16 * 1024, 32 * 1024];

/// Whether `len` is a drive-ROM image size the firmware will accept.
pub fn is_valid_drive_rom_size(len: usize) -> bool {
    DRIVE_ROM_SIZES.contains(&len)
}

/// Turn a `load_rom` failure into something that names the likely cause.
///
/// The endpoint's 412 covers three distinct firmware messages ("Drive ROM not
/// found", "Drive ROM is invalid", "ROM image is too large") and 423 means the
/// drive subsystem is locked; neither reads as anything but a number once
/// `DeviceError` has classified it.
fn drive_rom_error(drive: &str, e: DeviceError) -> String {
    let detail = match e {
        DeviceError::Http(412) => {
            "device rejected the image — a drive ROM must be exactly 16 KB or 32 KB".to_string()
        }
        DeviceError::NotFound => "device cannot open that file".to_string(),
        DeviceError::Http(423) => "drive is busy (subsystem locked) — try again".to_string(),
        other => other.to_string(),
    };
    format!("Drive {} ROM: {}", drive.to_uppercase(), detail)
}

/// Load a drive ROM that already lives on the device, and reset the drive
/// into it.
///
/// `drive` is `"a"`, `"b"` or `"softiec"`; `file_path` is a device path such as
/// `/Usb0/roms/1541-ii.rom`.
/// PUT /v1/drives/<drive>:load_rom?file=<path>
pub async fn load_drive_rom_async(
    host: &str,
    drive: &str,
    file_path: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}/v1/drives/{}:load_rom", host, drive);
    let client = crate::net_utils::build_device_client(REST_RUN_TIMEOUT_SECS)?;
    let req =
        crate::net_utils::with_password(client.put(&url).query(&[("file", file_path)]), password);
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| drive_rom_error(drive, e))?;
    let name = file_path.rsplit('/').next().unwrap_or(file_path);
    Ok(format!(
        "Drive {} now running {}",
        drive.to_uppercase(),
        name
    ))
}

/// Upload a drive ROM from this computer and reset the drive into it.
///
/// The same operation as [`load_drive_rom_async`] with the image in the request
/// body, so a ROM that is not on the device needs no separate FTP upload first.
/// POST /v1/drives/<drive>:load_rom
pub async fn upload_drive_rom_async(
    host: &str,
    drive: &str,
    label: &str,
    data: Vec<u8>,
    password: Option<&str>,
) -> Result<String, String> {
    if !is_valid_drive_rom_size(data.len()) {
        return Err(format!(
            "Drive {} ROM: {} is {} bytes — a drive ROM must be exactly 16 KB or 32 KB",
            drive.to_uppercase(),
            label,
            data.len()
        ));
    }
    let url = format!("{}/v1/drives/{}:load_rom", host, drive);
    let client = crate::net_utils::build_device_client(REST_RUN_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(
        client
            .post(&url)
            .header("Content-Type", "application/octet-stream")
            .body(data),
        password,
    );
    crate::net_utils::device_send(req)
        .await
        .map_err(|e| drive_rom_error(drive, e))?;
    Ok(format!(
        "Drive {} now running {}",
        drive.to_uppercase(),
        label
    ))
}

// ─────────────────────────────────────────────────────────────────
//  Cartridge bus timing capture  (GET /v1/machine:measure)
// ─────────────────────────────────────────────────────────────────

/// Outcome of a cartridge-bus timing capture.
///
/// The measurement block is an optional part of the FPGA build, and where it is
/// missing the call answers 501. That is commoner than the firmware's own docs
/// suggest: an Ultimate 64-II on 3.16 with FPGA 126 answers 501 too, not just
/// the cartridges. It is a fact about the hardware rather than a failure, so it
/// gets its own variant instead of an error string every caller would have to
/// pattern-match — the same split the video-palette start uses for "this
/// firmware cannot" versus "this went wrong".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusMeasurement {
    /// A VCD capture, ready to write out and open in a waveform viewer.
    Vcd(Vec<u8>),
    /// This FPGA build has no bus-measurement block, so there is nothing to
    /// capture on this hardware.
    Unsupported,
}

impl BusMeasurement {
    /// The capture's bytes, or `None` when the hardware cannot measure.
    pub fn vcd(&self) -> Option<&[u8]> {
        match self {
            BusMeasurement::Vcd(bytes) => Some(bytes),
            BusMeasurement::Unsupported => None,
        }
    }
}

/// Capture cartridge bus timing and return it as a VCD file.
///
/// The firmware samples the bus — dot clock, PHI2 and the copy the FPGA
/// recovers from it, the address and data buses, R/W and the tri-state
/// controls — and renders the capture as VCD text, so the result opens in any
/// waveform viewer without the conversion step the raw debug-trace stream
/// needs. The sample interval is the product's FPGA clock period (20, 16 or
/// 15 ns) and is recorded in the file itself.
/// GET /v1/machine:measure
pub async fn measure_bus_timing_async(
    host: &str,
    password: Option<&str>,
) -> Result<BusMeasurement, String> {
    let url = format!("{}/v1/machine:measure", host);
    // Sampling is instant but the firmware renders ~16k samples to VCD text on
    // an embedded CPU, so this outlasts the ordinary status-call budget.
    let client = crate::net_utils::build_device_client(REST_RUN_TIMEOUT_SECS)?;
    let req = crate::net_utils::with_password(client.get(&url), password);
    match crate::net_utils::device_send(req).await {
        Ok(resp) => {
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("Bus capture: {}", e))?;
            if bytes.is_empty() {
                return Err("Bus capture: device returned an empty capture".to_string());
            }
            Ok(BusMeasurement::Vcd(bytes.to_vec()))
        }
        // 501 is the documented answer where CAPAB_BUS_MEASURE is absent from
        // the FPGA build, which is the usual case — confirmed on an Ultimate
        // 64-II, not only on the cartridges the firmware docs mention.
        Err(DeviceError::Http(501)) => Ok(BusMeasurement::Unsupported),
        Err(e) => Err(format!("Bus capture: {}", e)),
    }
}

/// Write a VCD capture out through a save dialog. Returns the chosen path.
pub async fn save_bus_measurement_async(data: Vec<u8>) -> Result<String, String> {
    if data.is_empty() {
        return Err("Nothing captured".to_string());
    }
    let handle = rfd::AsyncFileDialog::new()
        .add_filter("Value Change Dump", &["vcd"])
        .set_file_name("bus_measurement.vcd")
        .save_file()
        .await
        .ok_or("Save cancelled")?;
    let path = handle.path().to_path_buf();
    tokio::fs::write(&path, &data)
        .await
        .map_err(|e| format!("Write error: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}

/// Read a drive ROM from this computer through an open dialog.
///
/// Returns the file's display name and bytes. The size is not checked here —
/// [`upload_drive_rom_async`] reports a wrong one against the drive it was
/// meant for.
pub async fn pick_drive_rom_async() -> Result<(String, Vec<u8>), String> {
    let handle = rfd::AsyncFileDialog::new()
        .add_filter("Drive ROM", &["rom", "bin"])
        .pick_file()
        .await
        .ok_or("Cancelled")?;
    let name = handle.file_name();
    let data = tokio::fs::read(handle.path())
        .await
        .map_err(|e| format!("Read error: {}", e))?;
    Ok((name, data))
}

#[cfg(test)]
mod drive_rom_tests {
    use super::*;

    /// `C1541::load_dos_from_file` accepts 16 KB and mirrors it, or takes 32 KB
    /// whole, and answers `SSRET_INVALID_DRIVE_ROM` for anything else. The
    /// local check exists so a wrong file is named before it is uploaded.
    #[test]
    fn only_the_two_firmware_rom_sizes_pass() {
        assert!(is_valid_drive_rom_size(16 * 1024));
        assert!(is_valid_drive_rom_size(32 * 1024));

        for wrong in [0, 1, 8 * 1024, 16 * 1024 - 1, 16 * 1024 + 1, 64 * 1024] {
            assert!(
                !is_valid_drive_rom_size(wrong),
                "{wrong} bytes is not a drive ROM the firmware accepts"
            );
        }
    }

    /// A 412 covers three different firmware messages and 423 means the drive
    /// subsystem is locked. Neither says anything useful once `DeviceError` has
    /// reduced it to a code, so both get named.
    #[test]
    fn rom_errors_name_their_cause() {
        let invalid = drive_rom_error("a", DeviceError::Http(412));
        assert!(invalid.starts_with("Drive A ROM:"), "got {invalid:?}");
        assert!(invalid.contains("16 KB or 32 KB"), "got {invalid:?}");

        let missing = drive_rom_error("b", DeviceError::NotFound);
        assert!(missing.contains("cannot open"), "got {missing:?}");
        assert!(missing.starts_with("Drive B ROM:"), "got {missing:?}");

        let locked = drive_rom_error("a", DeviceError::Http(423));
        assert!(locked.contains("busy"), "got {locked:?}");

        // Anything else still has to reach the user rather than vanish.
        let other = drive_rom_error("a", DeviceError::Timeout);
        assert!(other.contains(&DeviceError::Timeout.to_string()));
    }

    /// The size check has to happen before the body is sent, so a bad file
    /// never reaches the device at all.
    #[tokio::test]
    async fn a_wrong_sized_rom_is_refused_without_a_request() {
        // The host is deliberately unroutable: if the guard let this through,
        // the call would fail on the network instead, with a different message.
        let err = upload_drive_rom_async(
            "http://192.0.2.1",
            "a",
            "jiffydos.rom",
            vec![0u8; 1234],
            None,
        )
        .await
        .expect_err("a 1234-byte image is not a drive ROM");
        assert!(err.contains("1234 bytes"), "got {err:?}");
        assert!(err.contains("jiffydos.rom"), "got {err:?}");
    }
}

#[cfg(test)]
mod bus_measure_tests {
    use super::*;

    /// The 501 path is a statement about the FPGA build, not a failure, so it
    /// has to stay distinguishable from both a capture and an error.
    #[test]
    fn unsupported_is_not_an_empty_capture() {
        assert_eq!(BusMeasurement::Unsupported.vcd(), None);

        let capture = BusMeasurement::Vcd(b"$timescale 20 ns $end".to_vec());
        assert_eq!(capture.vcd().map(|b| b.len()), Some(21));
        assert_ne!(capture, BusMeasurement::Unsupported);
    }
}
