//! Live integration tests against a REAL Ultimate64 on the network.
//!
//! `#[ignore]`d so normal `cargo test` / CI never runs them. Run explicitly:
//!
//! ```text
//! # all read-only tests (safe): info, status, memory, config, drives, …
//! U64_TEST_HOST=10.0.0.139 cargo test -- --ignored live_ --nocapture
//!
//! # with a network password on the device
//! U64_TEST_HOST=10.0.0.139 U64_TEST_PASSWORD=secret cargo test -- --ignored live_
//!
//! # include state-changing tests (reset/type/config-write/drive-reset)
//! U64_TEST_HOST=10.0.0.139 U64_TEST_DESTRUCTIVE=1 cargo test -- --ignored live_
//!
//! # reboot is extra-gated (offline ~30s — sabotages a combined run)
//! U64_TEST_HOST=10.0.0.139 U64_TEST_DESTRUCTIVE=1 U64_TEST_REBOOT=1 \
//!     cargo test -- --ignored live_reboot --nocapture
//! ```
//!
//! Off-network (host unset) every test no-ops (SKIP, passes).
//!
//! ## Robustness
//! * The Ultimate64's HTTP server chokes on concurrent connections, so every
//!   test takes a process-wide [`device_lock`] — they run one-at-a-time even
//!   under parallel `cargo test`.
//! * The crate's `reqwest::blocking` client keep-alives sockets the device may
//!   have closed, so device reads/config fetches go through [`retry`], which
//!   retries transient EOF / connection-reset errors.
//!
//! ## Why sync `#[test]`, not `#[tokio::test]`
//! `ultimate64::Rest` wraps a `reqwest::blocking::Client` that owns a runtime;
//! dropping it inside a task panics. We drive async fns via a throwaway
//! `block_on` and keep the last `Arc` ref in the sync test body.

use crate::remote_device::RemoteDevice;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

// ── Harness helpers ─────────────────────────────────────────────────────────

fn test_host() -> Option<String> {
    std::env::var("U64_TEST_HOST")
        .ok()
        .filter(|s| !s.is_empty())
}

fn test_password() -> Option<String> {
    std::env::var("U64_TEST_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).ok().as_deref() == Some("1")
}

fn host_url(host: &str) -> String {
    format!("http://{}", host)
}

/// Serialize all live tests against the device — its HTTP server can't handle
/// concurrent connections. Poison-tolerant (a failing test shouldn't wedge the
/// rest). Held for the whole test via the returned guard.
fn device_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn connect(host: &str, password: Option<String>) -> Arc<Mutex<dyn RemoteDevice>> {
    let h = url::Host::parse(host).expect("U64_TEST_HOST is not a valid host/IP");
    let rest = ultimate64::Rest::new(&h, password).expect("failed to build Rest client");
    Arc::new(Mutex::new(rest))
}

fn block_on<F: Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build test runtime")
        .block_on(fut)
}

/// Whether an error looks like the device dropping the connection — worth a
/// retry rather than a failure.
fn is_transient(e: &str) -> bool {
    let s = e.to_lowercase();
    [
        "end of file",
        "connection",
        "reset",
        "broken",
        "empty reply",
        "eof",
        "timed out",
    ]
    .iter()
    .any(|m| s.contains(m))
}

/// Retry a device operation a few times on transient connection errors.
fn retry<T>(mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut last = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250 * attempt as u64));
        }
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if is_transient(&e) => {
                eprintln!("  (transient, retry {}): {}", attempt + 1, e);
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(format!("failed after retries: {}", last))
}

/// Read device memory through the app's real path, with transient-error retry.
fn read_mem(conn: &Arc<Mutex<dyn RemoteDevice>>, addr: u16, len: u32) -> Result<Vec<u8>, String> {
    retry(|| block_on(crate::api::read_memory_async(conn.clone(), addr, len)))
}

/// Run a blocking `RemoteDevice` call off the async context, with retry. `conn`
/// is cloned in, so the caller's retained ref stays the last one.
fn on_device<T: Send + 'static>(
    conn: &Arc<Mutex<dyn RemoteDevice>>,
    f: impl Fn(&dyn RemoteDevice) -> anyhow::Result<T> + Send + Sync + 'static,
) -> Result<T, String> {
    let f = Arc::new(f);
    retry(|| {
        let c = conn.clone();
        let f = f.clone();
        block_on(async move {
            tokio::task::spawn_blocking(move || f(&*c.lock().unwrap()).map_err(|e| e.to_string()))
                .await
                .unwrap()
        })
    })
}

/// A status poll as the app makes it on a brand-new connection: nothing known
/// about the device's capabilities yet.
fn fetch_status_fresh(host: &str, conn: &Arc<Mutex<dyn RemoteDevice>>) -> crate::StatusInfo {
    fetch_status_knowing(host, conn, crate::device_caps::DeviceCaps::default())
}

/// A status poll carrying what an earlier poll on this connection learned.
fn fetch_status_knowing(
    host: &str,
    conn: &Arc<Mutex<dyn RemoteDevice>>,
    known: crate::device_caps::DeviceCaps,
) -> crate::StatusInfo {
    let ctx = crate::CapsContext {
        host: host.to_string(),
        password: test_password(),
        known,
    };
    retry(|| block_on(crate::fetch_status(conn.clone(), ctx.clone())).map_err(|e| e.to_string()))
        .expect("fetch_status failed — reachable? password correct?")
}

/// Where the VIC is currently reading its text screen from.
///
/// Not simply `$0400`: a program can move the screen within the VIC bank
/// (`$D018` bits 4-7) and move the bank itself (`$DD00` bits 0-1, inverted).
/// A check that reads `$0400` regardless passes or fails on whatever happens
/// to be lying there, not on what is displayed.
fn screen_base(conn: &Arc<Mutex<dyn RemoteDevice>>) -> u16 {
    let d018 = read_mem(conn, 0xD018, 1).expect("read $D018 failed")[0];
    let dd00 = read_mem(conn, 0xDD00, 1).expect("read $DD00 failed")[0];
    screen_base_from(d018, dd00)
}

fn screen_base_from(d018: u8, dd00: u8) -> u16 {
    let bank = u16::from(3 - (dd00 & 0x03)) * 0x4000;
    bank + u16::from(d018 >> 4) * 0x0400
}

/// The power-on values must resolve to the familiar `$0400`, and a relocated
/// screen must not — otherwise the helper is just an expensive constant.
#[test]
fn screen_base_follows_the_vic_bank_and_screen_pointer() {
    assert_eq!(screen_base_from(0x15, 0x97), 0x0400, "power-on defaults");
    assert_eq!(
        screen_base_from(0x35, 0x97),
        0x0C00,
        "screen moved in bank 0"
    );
    assert_eq!(screen_base_from(0x15, 0x94), 0xC400, "bank 3 selected");
}

/// The 1000 screen codes the VIC is displaying right now.
fn read_screen(conn: &Arc<Mutex<dyn RemoteDevice>>) -> Vec<u8> {
    let base = screen_base(conn);
    read_mem(conn, base, 1000).expect("screen read failed")
}

fn contains_run(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Poll the displayed screen until `pred` holds, or give up after `timeout`.
/// Returns the last screen read either way, so a failure can show it.
fn wait_for_screen(
    conn: &Arc<Mutex<dyn RemoteDevice>>,
    timeout: Duration,
    pred: impl Fn(&[u8]) -> bool,
) -> (bool, Vec<u8>) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let screen = read_screen(conn);
        if pred(&screen) {
            return (true, screen);
        }
        if std::time::Instant::now() >= deadline {
            return (false, screen);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

macro_rules! host_or_skip {
    () => {
        match test_host() {
            Some(h) => h,
            None => {
                eprintln!("SKIP: set U64_TEST_HOST=<ip> to run live tests");
                return;
            }
        }
    };
}

macro_rules! require_flag {
    ($flag:literal, $why:literal) => {
        if !env_flag($flag) {
            eprintln!(concat!("SKIP: set ", $flag, "=1 to run ", $why));
            return;
        }
    };
}

// ── Read-only tests (need only U64_TEST_HOST) ───────────────────────────────

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_fetch_status() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let status = fetch_status_fresh(&host, &conn);
    assert!(status.connected, "device reported not connected");
    let info = status.device_info.expect("no device info returned");
    println!("Connected to: {}", info);
    assert!(!info.is_empty());
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_device_info() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let info = on_device(&conn, |d| d.info()).expect("info() failed");
    println!(
        "product={} fw={} fpga={}",
        info.product, info.firmware_version, info.fpga_version
    );
    assert!(!info.product.is_empty());
    assert!(!info.firmware_version.is_empty());
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_drive_list() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let drives = on_device(&conn, |d| d.drive_list()).expect("drive_list() failed");
    println!("drives: {:?}", drives.keys().collect::<Vec<_>>());
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_read_screen_ram() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let screen = read_mem(&conn, 0x0400, 1000).expect("read screen RAM failed");
    assert_eq!(screen.len(), 1000, "expected a full 1000-byte screen read");
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_read_common_regions() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let regions = [
        ("zero page", 0x0000u16, 256u32),
        ("stack", 0x0100, 256),
        ("BASIC ROM", 0xA000, 256),
        ("color RAM", 0xD800, 256),
        ("KERNAL ROM", 0xE000, 256),
    ];
    for (label, addr, len) in regions {
        let bytes = read_mem(&conn, addr, len)
            .unwrap_or_else(|e| panic!("read {} @ ${:04X} failed: {}", label, addr, e));
        assert_eq!(bytes.len(), len as usize, "{} short read", label);
        println!("{:<11} ${:04X}: {:02X?}…", label, addr, &bytes[..8]);
    }
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_read_full_64k() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    // Exercises read_memory_async's u16-length chunking on real hardware.
    let all = read_mem(&conn, 0, 65_536).expect("full 64K read failed");
    assert_eq!(all.len(), 65_536);
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_read_write_read_roundtrip() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    // $02/$03 are unused zero-page scratch on a stock C64.
    let original = read_mem(&conn, 0x0002, 2).expect("initial read failed");
    retry(|| block_on(crate::api::write_byte_async(conn.clone(), 0x0002, 0x42)))
        .expect("write failed");
    let after = read_mem(&conn, 0x0002, 1).expect("read-back failed");
    assert_eq!(after, vec![0x42], "written byte did not read back");
    retry(|| {
        block_on(crate::api::write_byte_async(
            conn.clone(),
            0x0002,
            original[0],
        ))
    })
    .expect("restore failed");
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_config_list_categories() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let (url, pw) = (host_url(&host), test_password());
    let cats = retry(|| block_on(crate::config_api::fetch_categories(url.clone(), pw.clone())))
        .expect("fetch_categories failed");
    println!("{} config categories: {:?}", cats.len(), cats);
    assert!(!cats.is_empty(), "device returned no config categories");
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_config_load_every_category() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let (url, pw) = (host_url(&host), test_password());
    let cats = retry(|| block_on(crate::config_api::fetch_categories(url.clone(), pw.clone())))
        .expect("fetch_categories failed");
    let mut total = 0usize;
    for cat in &cats {
        let (name, items) = retry(|| {
            block_on(crate::config_api::fetch_category_items(
                url.clone(),
                cat.clone(),
                pw.clone(),
            ))
        })
        .unwrap_or_else(|e| panic!("category '{}' failed to load: {}", cat, e));
        println!("  {:<32} {} items", name, items.len());
        total += items.len();
    }
    println!("loaded {} categories, {} items total", cats.len(), total);
    assert!(total > 0, "no config items across any category");
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_config_item_details() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let (url, pw) = (host_url(&host), test_password());
    let cats = retry(|| block_on(crate::config_api::fetch_categories(url.clone(), pw.clone())))
        .expect("fetch_categories failed");
    let cat = cats.first().expect("no categories").clone();
    let (_, items) = retry(|| {
        block_on(crate::config_api::fetch_category_items(
            url.clone(),
            cat.clone(),
            pw.clone(),
        ))
    })
    .expect("fetch_category_items failed");
    let item = items.first().expect("category has no items");
    let (name, details) = retry(|| {
        block_on(crate::config_api::fetch_item_details(
            url.clone(),
            cat.clone(),
            item.name.clone(),
            pw.clone(),
        ))
    })
    .expect("fetch_item_details failed");
    println!(
        "item '{}' current={:?} details={:?}",
        name, item.current_value, details
    );
}

#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_debugreg_read() {
    let host = host_or_skip!();
    let _serial = device_lock();
    // Only Ultimate 64-class hardware has the register, so a device refusing
    // the call is a legitimate answer. A device that answers and is then
    // misread is not: that is this app failing to parse the documented body,
    // which is exactly how the read was broken before.
    match block_on(crate::api::read_debugreg_async(
        &host_url(&host),
        test_password().as_deref(),
    )) {
        Ok(v) => println!("debug register $D7FF = ${:02X}", v),
        Err(e) if e.contains("could not parse") => {
            panic!("the device answered but the value was not understood: {e}")
        }
        Err(e) => println!("debugreg not available (expected on non-U64): {}", e),
    }
}

// ── State-changing tests (need U64_TEST_DESTRUCTIVE=1) ──────────────────────

#[test]
#[ignore = "DESTRUCTIVE: resets the C64. Set U64_TEST_HOST + U64_TEST_DESTRUCTIVE=1"]
fn live_reset_machine() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    block_on(crate::api::reset_machine_async(
        &host_url(&host),
        test_password().as_deref(),
    ))
    .expect("reset failed");
    println!("Reset sent to {}", host);
}

#[test]
#[ignore = "DESTRUCTIVE: types into the C64 keyboard buffer. Set U64_TEST_DESTRUCTIVE=1"]
fn live_type_text() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    // Harmless: types spaces + RETURN at whatever prompt is showing.
    block_on(crate::api::type_text_async(
        &host_url(&host),
        "  \n",
        test_password().as_deref(),
    ))
    .expect("type_text failed");
    println!("Typed test keystrokes to {}", host);
}

/// Guards the fix for the "Load timed out — device may be offline" reports:
/// `run_prg` answers only after the device has reset and DMA-loaded, which took
/// a fixed ~8s on an Ultimate II+ (fw 3.14) and ~1.9s on a C64 Ultimate
/// (fw 1.1.0). The old 5s cap sat between those two figures, so the II+ failed
/// every load while this machine passed — which is why it went unnoticed.
///
/// Asserts the real latency still fits inside REST_RUN_TIMEOUT_SECS, and prints
/// it so a firmware regression shows up as a number rather than a mystery.
#[test]
#[ignore = "DESTRUCTIVE: resets the C64 and runs a program. Set U64_TEST_DESTRUCTIVE=1"]
fn live_run_prg_completes_within_the_run_timeout() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");

    // `10 SYS 2061` plus real 6502 code at 2061 ($080D) that stamps a marker
    // into unused RAM. An earlier version of this test stopped at the BASIC
    // stub — but 2061 was then past the end of the payload, so it SYS'd into
    // uninitialised RAM and proved nothing. The marker is what makes this a
    // test of *execution* rather than of upload latency.
    //
    //   $0801  0B 08 0A 00 9E "2061" 00   line 10: SYS 2061
    //   $080B  00 00                      end of program
    //   $080D  A9 42     LDA #$42
    //          8D 00 C0  STA $C000
    //          A9 43     LDA #$43
    //          8D 01 C0  STA $C001
    //          60        RTS
    let prg: &[u8] = &[
        0x01, 0x08, // load address $0801
        0x0b, 0x08, 0x0a, 0x00, 0x9e, 0x32, 0x30, 0x36, 0x31, 0x00, // 10 SYS 2061
        0x00, 0x00, // end of BASIC program
        0xa9, 0x42, 0x8d, 0x00, 0xc0, // LDA #$42 : STA $C000
        0xa9, 0x43, 0x8d, 0x01, 0xc0, // LDA #$43 : STA $C001
        0x60, // RTS
    ];
    let conn = connect(&host, test_password());

    // Clear the marker bytes first, so a stale value can't fake a pass.
    on_device(&conn, |d| d.write_mem(0xC000, &[0x00, 0x00])).expect("failed to clear marker");
    let before = read_mem(&conn, 0xC000, 2).expect("marker read failed");
    assert_eq!(before, vec![0x00, 0x00], "marker did not clear");

    let started = std::time::Instant::now();
    block_on(crate::net_utils::run_blocking(
        crate::net_utils::REST_RUN_TIMEOUT_SECS,
        "Load",
        {
            let prg = prg.to_vec();
            let conn = conn.clone();
            move || {
                let c = conn.lock().unwrap();
                c.run_prg(&prg).map_err(|e| e.to_string())
            }
        },
    ))
    .expect("run_prg failed (or exceeded REST_RUN_TIMEOUT_SECS)");
    let elapsed = started.elapsed();

    println!(
        "run_prg on {} answered in {:.2}s",
        host,
        elapsed.as_secs_f32()
    );
    assert!(
        elapsed < Duration::from_secs(crate::net_utils::REST_RUN_TIMEOUT_SECS),
        "run_prg took {:?}, at or beyond the {}s budget",
        elapsed,
        crate::net_utils::REST_RUN_TIMEOUT_SECS
    );

    // The program must actually have executed, not merely been uploaded.
    std::thread::sleep(Duration::from_millis(1500));
    let marker = read_mem(&conn, 0xC000, 2).expect("marker read failed");
    assert_eq!(
        marker,
        vec![0x42, 0x43],
        "program was loaded but never ran (marker at $C000 is {marker:02X?})"
    );
    println!("marker $C000 = {marker:02X?} — program executed");
}

/// Exercises the port-64 `CMD_RUN_IMG` disk path end to end with a real 174848
/// byte d64 — the payload that crosses the 24-bit length field's 16-bit
/// boundary, and the transfer that previously had no timeout at all.
///
/// Needs a d64: set `U64_TEST_D64=/path/to/image.d64`.
#[test]
#[ignore = "DESTRUCTIVE: mounts and boots a disk. Set U64_TEST_DESTRUCTIVE=1 + U64_TEST_D64=<path>"]
fn live_315_mount_d64_over_port64() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");

    let Some(path) = std::env::var("U64_TEST_D64").ok().filter(|s| !s.is_empty()) else {
        eprintln!("SKIP: set U64_TEST_D64=<path to a .d64> to run the disk-boot test");
        return;
    };
    let image = std::fs::read(&path).expect("could not read U64_TEST_D64");
    println!("Booting {} ({} bytes) on {}", path, image.len(), host);

    let started = std::time::Instant::now();
    block_on(crate::port64::mount_disk_image(
        host.clone(),
        test_password(),
        image,
    ))
    .expect("port-64 CMD_MOUNT_IMG failed");
    println!(
        "CMD_MOUNT_IMG accepted in {:.2}s",
        started.elapsed().as_secs_f32()
    );

    // What this test can assert deterministically, and what it deliberately
    // cannot:
    //
    // The firmware mounts the image and resets the machine; the C64 then loads
    // the game through the *emulated 1541 at authentic speed*. Measured on this
    // device, a real game disk took ~60s to reach its title screen — and the
    // figure is game-dependent (a fastloader is much quicker, a plain KERNAL
    // loader much slower). So asserting "the game is on screen" by a fixed
    // deadline is inherently flaky: an earlier draft of this test waited 8s,
    // concluded the disk "did not boot", and was simply looking too early.
    //
    // Instead assert the two things the command is actually responsible for:
    // the image is mounted on drive A, and the machine was reset to BASIC ready
    // to load it. Whether the game finishes loading is the 1541's business.
    std::thread::sleep(Duration::from_secs(5));
    let conn = connect(&host, test_password());

    let drives = on_device(&conn, |d| d.drive_list()).expect("drive_list failed");
    let drive_a = drives.get("a").expect("no drive A reported");
    let mounted = format!("{:?}", drive_a);
    assert!(
        mounted.contains("tcpimage"),
        "drive A is not carrying the uploaded image: {mounted}"
    );
    println!("drive A mounted: {mounted}");

    // The machine must have been reset by the command — at this point it is at
    // the BASIC banner, loading. (Later it will leave the banner on its own.)
    let screen = read_mem(&conn, 0x0400, 1000).expect("screen read failed");
    let blank = screen.iter().all(|&b| b == 0x20);
    assert!(
        !blank,
        "screen is entirely blank — machine did not come back up"
    );
    println!("Image mounted and machine reset; the 1541 loads from here (~60s for this disk)");
}

// ── Firmware 3.15 API (auto-skips on older firmware) ────────────────────────

/// Resolve the device's capabilities the way the app does — through the status
/// poll, which asks the device when its version number cannot say. Returns
/// `None` (and prints why) when the device lacks the API, so these tests are
/// safe to run against any host in the fleet.
fn caps_or_skip(host: &str) -> Option<crate::device_caps::DeviceCaps> {
    let conn = connect(host, test_password());
    let status = fetch_status_fresh(host, &conn);
    let device = status.device_info.unwrap_or_default();
    if !status.caps.has_315_api() {
        eprintln!("SKIP: {device} does not provide the extended REST API");
        return None;
    }
    println!("{device}: extended REST API present");
    Some(status.caps)
}

/// The regression guard for the C64 Ultimate: its firmware numbers itself
/// below 3.15 yet answers every gated call, so the gate has to come from
/// asking the device. Whatever the version says, the gate must agree with
/// what the device actually does — in both directions.
#[test]
#[ignore = "requires a real Ultimate; set U64_TEST_HOST=<ip>"]
fn live_capability_gate_agrees_with_what_the_device_answers() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());

    let status = fetch_status_fresh(&host, &conn);
    let firmware = status.firmware.clone().unwrap_or_default();
    let by_version_alone =
        crate::device_caps::DeviceCaps::from_firmware(Some(&firmware)).has_315_api();
    let gate = status.caps.has_315_api();
    println!(
        "{}: version compare alone says {}, resolved gate says {}",
        status.device_info.clone().unwrap_or_default(),
        by_version_alone,
        gate
    );
    assert!(
        !status.caps.needs_probe(),
        "a successful poll must leave the question settled"
    );

    // Independent evidence, from calls other than the one used as the probe.
    let file_info = block_on(crate::api_315::file_info(
        &host,
        test_password().as_deref(),
        "/Temp",
    ));
    let input_state = block_on(async {
        let client = crate::net_utils::build_device_client(5).unwrap();
        let req = crate::net_utils::with_password(
            client.get(format!("http://{}/v1/machine:input", host)),
            test_password().as_deref(),
        );
        req.send().await.map(|r| r.status().as_u16())
    })
    .expect("machine:input request failed");
    println!("files/Temp:info -> {file_info:?}");
    println!("GET machine:input -> HTTP {input_state}");

    if gate {
        assert!(
            matches!(file_info, Ok(Some(_))),
            "gate is open but files:info did not answer: {file_info:?}"
        );
        assert_ne!(input_state, 404, "gate is open but machine:input is absent");
    } else {
        assert_eq!(
            input_state, 404,
            "gate is closed but the device has machine:input — features are being hidden"
        );
    }

    // The answer must ride along to the next poll instead of being re-asked.
    let again = fetch_status_knowing(&host, &conn, status.caps.clone());
    assert_eq!(again.caps, status.caps, "a second poll changed the answer");
}

#[test]
#[ignore = "requires an Ultimate on firmware 3.15+; set U64_TEST_HOST=<ip>"]
fn live_315_heap_stats() {
    let host = host_or_skip!();
    let _serial = device_lock();
    if caps_or_skip(&host).is_none() {
        return;
    }
    let h = block_on(crate::api_315::heap_stats(
        &host,
        test_password().as_deref(),
    ))
    .expect("heap_stats failed");
    println!(
        "heap: free {} / total {} ({:.0}% used), min ever free {}",
        h.free,
        h.total,
        h.used_fraction() * 100.0,
        h.min_ever_free
    );
    assert!(h.total > 0, "a device must report a heap total");
    assert!(h.free <= h.total, "free cannot exceed total");
    assert!(
        h.min_ever_free <= h.free,
        "low water mark cannot exceed current free"
    );
}

/// The menu screen is 2000 bytes when the menu is open, and a 404 (mapped to
/// `None`) when it is not — both are correct answers, so this asserts the
/// shape of whichever one comes back rather than forcing the menu open.
#[test]
#[ignore = "requires an Ultimate on firmware 3.15+; set U64_TEST_HOST=<ip>"]
fn live_315_menu_screen() {
    let host = host_or_skip!();
    let _serial = device_lock();
    if caps_or_skip(&host).is_none() {
        return;
    }
    match block_on(crate::api_315::menu_screen(
        &host,
        test_password().as_deref(),
    ))
    .expect("menu_screen failed")
    {
        Some(screen) => {
            assert_eq!(screen.codes.len(), crate::api_315::MENU_CELLS);
            assert_eq!(screen.colors.len(), crate::api_315::MENU_CELLS);
            // The menu buffer is ASCII, not C64 screen codes — 0x55 is "U".
            // 0x02 is the horizontal rule the menu draws separators with.
            let decode = |row: &[u8]| -> String {
                row.iter()
                    .map(|&c| match c {
                        0x20..=0x7e => c as char,
                        0x02 => '\u{2500}',
                        _ => ' ',
                    })
                    .collect()
            };
            println!("menu is open; row 0: {:?}", decode(screen.row(0)));
            assert!(
                screen.codes.iter().any(|&c| c != 0x20),
                "an open menu cannot be entirely blank"
            );
        }
        None => println!("menu is not on screen (404) — the documented way to ask"),
    }
}

#[test]
#[ignore = "requires an Ultimate on firmware 3.15+; set U64_TEST_HOST=<ip>"]
fn live_315_file_info_reports_missing_files_as_none() {
    let host = host_or_skip!();
    let _serial = device_lock();
    if caps_or_skip(&host).is_none() {
        return;
    }
    let missing = block_on(crate::api_315::file_info(
        &host,
        test_password().as_deref(),
        "/Temp/definitely-not-here-9f3a.d64",
    ))
    .expect("a missing file is not an error");
    assert_eq!(missing, None, "404 must map to None, not an Err");
    println!("missing file correctly reported as None");
}

/// Formats a real image on the device, then reads it back through `files:info`
/// to prove the bytes actually landed.
#[test]
#[ignore = "DESTRUCTIVE: writes a disk image to the device. Set U64_TEST_DESTRUCTIVE=1"]
fn live_315_create_disk_image_roundtrip() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    if caps_or_skip(&host).is_none() {
        return;
    }
    let dir = std::env::var("U64_TEST_DISK_DIR").unwrap_or_else(|_| "Temp".to_string());
    let path = format!("{}/u64mgr-selftest.d64", dir.trim_matches('/'));
    let pw = test_password();

    // The firmware refuses to overwrite and there is no REST delete, so a
    // repeat run legitimately finds the image already there. Treat that as the
    // same outcome rather than leaving a test that only passes once.
    match block_on(crate::api_315::create_disk_image(
        &host,
        pw.as_deref(),
        &path,
        crate::api_315::DiskKind::D64 { tracks: None },
        Some("SELFTEST"),
    )) {
        Ok(written) => {
            println!("created {} ({} bytes written)", path, written);
            assert_eq!(written, 174_848, "a 35-track D64 is 174848 bytes");
        }
        Err(e) if e.to_uppercase().contains("EXISTS") => {
            println!(
                "{} already existed from an earlier run — verifying it",
                path
            );
        }
        Err(e) => panic!("create_disk_image failed: {e}"),
    }

    let info = block_on(crate::api_315::file_info(&host, pw.as_deref(), &path))
        .expect("file_info failed")
        .expect("the image we just created must exist");
    println!("files:info -> {:?}", info);
    assert_eq!(info.size, 174_848, "a 35-track D64 is 174848 bytes on disk");
    assert_eq!(info.extension.to_uppercase(), "D64");
}

/// The regression guard for the bug this suite missed: a disk that mounts but
/// never boots.
///
/// The earlier version of the mount test asserted only that the image was
/// mounted and the machine had reset — both of which `CMD_RUN_IMG` does — so it
/// passed while every `.d64` sat at the BASIC banner forever. What actually
/// matters is that the machine *leaves* the banner.
///
/// Requires hardware where DMA `run_prg` reaches the machine. A cartridge
/// stacked inside an Ultimate 64 does not qualify: DMA never reaches the host
/// there, so this is opt-in via `U64_TEST_DISK_BOOT=1` rather than failing on
/// a rig that cannot pass it.
#[test]
#[ignore = "DESTRUCTIVE: boots a disk. Set U64_TEST_DESTRUCTIVE=1 U64_TEST_DISK_BOOT=1 U64_TEST_D64=<path>"]
fn live_disk_actually_boots_after_mount() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    require_flag!(
        "U64_TEST_DISK_BOOT",
        "the disk-boot check (needs working DMA)"
    );

    let Some(path) = std::env::var("U64_TEST_D64").ok().filter(|s| !s.is_empty()) else {
        eprintln!("SKIP: set U64_TEST_D64=<path to a .d64>");
        return;
    };
    let conn = connect(&host, test_password());
    let pw = test_password();

    block_on(crate::api::run_local_disk_async(
        &host,
        std::path::Path::new(&path),
        "a",
        pw.as_deref(),
        Some(conn.clone()),
    ))
    .expect("run_local_disk_async failed");

    // "COMMODORE 64 BASIC" in screen codes. Leaving this behind is the only
    // evidence the disk actually started.
    const BANNER: &[u8] = &[
        0x03, 0x0f, 0x0d, 0x0d, 0x0f, 0x04, 0x0f, 0x12, 0x05, 0x20, 0x36, 0x34, 0x20, 0x02, 0x01,
        0x13, 0x09, 0x03,
    ];
    // Where the VIC is actually fetching characters from. Reading $0400 alone is
    // not enough: a demo that relocates the screen leaves the stale BASIC banner
    // sitting there, so a fixed-address check reports "never booted" while the
    // demo is plainly running somewhere else.
    let screen_addr = |c: &Arc<Mutex<dyn RemoteDevice>>| -> u16 {
        let d018 = read_mem(c, 0xD018, 1).map(|v| v[0]).unwrap_or(0x15);
        let dd00 = read_mem(c, 0xDD00, 1).map(|v| v[0]).unwrap_or(0x97);
        let bank = (!dd00 & 3) as u16 * 16384;
        bank + ((d018 >> 4) & 0x0F) as u16 * 1024
    };

    for i in 1..=20 {
        std::thread::sleep(Duration::from_secs(2));
        let addr = screen_addr(&conn);
        let screen = read_mem(&conn, addr, 1000).expect("screen read failed");
        let at_banner = screen.windows(BANNER.len()).any(|w| w == BANNER);
        let blank = screen.iter().all(|&b| b == 0x20);
        // A relocated screen is itself proof something took the machine over.
        if addr != 0x0400 || (!at_banner && !blank) {
            println!("disk booted after ~{}s (screen at ${:04X})", i * 2, addr);
            return;
        }
    }
    panic!("disk never left the BASIC banner after 40s — it mounted but did not boot");
}

/// Cartridges answer 501 to `machine:input` — the firmware registers the call
/// but the hardware cannot drive keyboard or joystick lines. Callers rely on
/// that being `Unsupported` (so they fall back) rather than a hard failure,
/// so pin the behaviour on whichever product is under test.
#[test]
#[ignore = "requires an Ultimate on firmware 3.15+; set U64_TEST_HOST=<ip>"]
fn live_315_input_reports_hardware_support_honestly() {
    let host = host_or_skip!();
    let _serial = device_lock();
    if caps_or_skip(&host).is_none() {
        return;
    }
    // Releasing everything is the safest probe: it presses nothing.
    let events = [crate::api_315::InputEvent::ReleaseAll];
    match block_on(crate::api_315::send_input(
        &host,
        test_password().as_deref(),
        &events,
    )) {
        Ok(()) => println!("machine:input is supported on this hardware"),
        Err(crate::device_caps::CapError::Unsupported(why)) => {
            println!("machine:input unsupported here (expected on a cartridge): {why}");
        }
        Err(other) => panic!("unexpected failure from machine:input: {other}"),
    }
}

#[test]
#[ignore = "DESTRUCTIVE: resets drive A. Set U64_TEST_DESTRUCTIVE=1"]
fn live_drive_reset() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    block_on(crate::api::drive_reset_async(
        &host_url(&host),
        "a",
        test_password().as_deref(),
    ))
    .expect("drive reset failed");
    println!("Drive A reset on {}", host);
}

#[test]
#[ignore = "DESTRUCTIVE: writes a config value (echoes current back). Set U64_TEST_DESTRUCTIVE=1"]
fn live_config_write_roundtrip() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    let (url, pw) = (host_url(&host), test_password());
    let cats = retry(|| block_on(crate::config_api::fetch_categories(url.clone(), pw.clone())))
        .expect("fetch_categories failed");

    // First NON-network category with an item; write its current value straight
    // back (a no-op change that still exercises the save path). Network
    // categories intentionally drop the connection, so we skip them.
    for cat in cats {
        if crate::config_api::is_network_related_category(&cat) {
            continue;
        }
        let items = match retry(|| {
            block_on(crate::config_api::fetch_category_items(
                url.clone(),
                cat.clone(),
                pw.clone(),
            ))
        }) {
            Ok((_, items)) if !items.is_empty() => items,
            _ => continue,
        };
        let item = &items[0];
        let mut inner = HashMap::new();
        inner.insert(item.name.clone(), item.current_value.clone());
        let mut changes = HashMap::new();
        changes.insert(cat.clone(), inner);

        let res = block_on(crate::config_api::save_batch_changes(url, changes, pw))
            .expect("save_batch_changes failed");
        println!(
            "echoed {}/{} = {:?} → {}",
            cat, item.name, item.current_value, res
        );
        return;
    }
    panic!("found no non-network config item to exercise the write path");
}

#[test]
#[ignore = "VERY DESTRUCTIVE: reboots the device (offline ~30s). Set U64_TEST_DESTRUCTIVE=1 + U64_TEST_REBOOT=1"]
fn live_reboot_machine() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    require_flag!(
        "U64_TEST_REBOOT",
        "the reboot test (it sabotages a combined run)"
    );
    block_on(crate::api::reboot_machine_async(
        &host_url(&host),
        test_password().as_deref(),
    ))
    .expect("reboot failed");
    println!("Reboot sent to {}", host);
}

/// Drives the app's own key-injection path against the device and checks the
/// result is classified the way the UI depends on: a cartridge must report
/// `Unsupported` (so the controls retire) rather than a generic failure.
#[test]
#[ignore = "requires an Ultimate on firmware 3.15+; set U64_TEST_HOST=<ip>"]
fn live_315_named_key_injection_is_classified_correctly() {
    let host = host_or_skip!();
    let _serial = device_lock();
    if caps_or_skip(&host).is_none() {
        return;
    }
    // RUN/STOP is harmless at a BASIC prompt and in the menu alike.
    let events = [crate::api_315::InputEvent::Keyboard {
        inputs: vec!["run_stop".to_string()],
        transition: crate::api_315::Transition::Tap,
    }];
    match block_on(crate::api_315::send_input(
        &host,
        test_password().as_deref(),
        &events,
    )) {
        Ok(()) => println!("key injection works on this hardware"),
        Err(crate::device_caps::CapError::Unsupported(why)) => {
            println!("key injection unsupported here (expected on a cartridge): {why}");
            assert!(
                why.contains("Ultimate 64-class hardware"),
                "the UI latches on this exact wording: {why}"
            );
        }
        Err(other) => panic!("unexpected failure: {other}"),
    }
}

/// Proves an injected joystick press is seen by the C64 itself, not merely
/// accepted by the REST layer: fire on port 2 must pull bit 4 of CIA 1 port A
/// (`$DC00`) low, and releasing must let it go high again.
///
/// The release goes through `ReleaseAll` on purpose. That event used to be
/// serialised as `releaseall`, which the firmware rejects — so a stick held
/// when the app let go stayed held on the device.
#[test]
#[ignore = "DESTRUCTIVE: presses fire on joystick port 2. Needs Ultimate 64-class hardware. Set U64_TEST_DESTRUCTIVE=1"]
fn live_315_injected_joystick_press_reaches_the_cia_port() {
    use crate::api_315::{InputEvent, JoyInput, Transition};
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    if caps_or_skip(&host).is_none() {
        return;
    }
    let conn = connect(&host, test_password());
    let pw = test_password();
    const FIRE: u8 = 0x10;
    let port_a = || read_mem(&conn, 0xDC00, 1).expect("read $DC00 failed")[0];

    let before = port_a();
    let press = [InputEvent::Joystick {
        port: 2,
        inputs: vec![JoyInput::Fire],
        transition: Transition::Press,
    }];
    match block_on(crate::api_315::send_input(&host, pw.as_deref(), &press)) {
        Ok(()) => {}
        Err(crate::device_caps::CapError::Unsupported(why)) => {
            eprintln!("SKIP: this hardware cannot inject input: {why}");
            return;
        }
        Err(other) => panic!("joystick press was refused: {other}"),
    }
    let held = port_a();

    // Release before asserting anything, so a failed assertion cannot leave
    // fire held down on the user's machine.
    let released = block_on(crate::api_315::send_input(
        &host,
        pw.as_deref(),
        &[InputEvent::ReleaseAll],
    ));
    let after = port_a();
    println!("$DC00 before ${before:02X}, fire held ${held:02X}, after release ${after:02X}");

    released.expect("release_all was refused — a held input would stay stuck");
    assert_ne!(before & FIRE, 0, "fire was already down before the test");
    assert_eq!(held & FIRE, 0, "fire press did not reach $DC00");
    assert_ne!(after & FIRE, 0, "fire is still down after release_all");
}

/// Proves injected keys reach the running machine: after a reset to BASIC,
/// text typed through the app's own event builder must appear on the screen
/// the VIC is displaying, and injected DEL presses must remove it again.
///
/// The screen is located through `$D018`/`$DD00` rather than assumed at
/// `$0400`, and the reset is what makes the outcome deterministic — typing
/// into whatever program happened to be running proves nothing either way.
#[test]
#[ignore = "DESTRUCTIVE: resets the C64 and types at the BASIC prompt. Needs Ultimate 64-class hardware. Set U64_TEST_DESTRUCTIVE=1"]
fn live_315_injected_keys_appear_on_the_displayed_screen() {
    use crate::api_315::{InputEvent, Transition};
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    if caps_or_skip(&host).is_none() {
        return;
    }
    let conn = connect(&host, test_password());
    let pw = test_password();

    block_on(crate::api::reset_machine_async(
        &host_url(&host),
        pw.as_deref(),
    ))
    .expect("reset failed");
    // "READY." in screen codes.
    const READY: &[u8] = &[0x12, 0x05, 0x01, 0x04, 0x19, 0x2E];
    // A reset does not clear RAM, so the prompt from *before* the reset is
    // still in screen memory until the KERNAL wipes it. Waiting for READY
    // alone matches that stale text at once, and keys sent then are lost in
    // the boot — observed: typing straight after the first match typed
    // nothing. So wait for the old prompt to go, then for the new one.
    wait_for_screen(&conn, Duration::from_secs(3), |s| !contains_run(s, READY));
    let (ready, _) = wait_for_screen(&conn, Duration::from_secs(15), |s| contains_run(s, READY));
    assert!(ready, "machine did not reach the BASIC prompt after reset");
    // READY. is printed just before BASIC starts reading the keyboard.
    std::thread::sleep(Duration::from_millis(500));

    // A run of characters BASIC's banner never contains.
    const TYPED: &str = "zxq7";
    const TYPED_CODES: &[u8] = &[0x1A, 0x18, 0x11, 0x37];
    let (_, clean) = wait_for_screen(&conn, Duration::ZERO, |_| true);
    assert!(
        !contains_run(&clean, TYPED_CODES),
        "marker text is on screen before anything was typed"
    );

    let events = crate::input_315::type_text_events(TYPED);
    assert_eq!(
        events.len(),
        TYPED.len(),
        "every marker character has a key"
    );
    match block_on(crate::api_315::send_input(&host, pw.as_deref(), &events)) {
        Ok(()) => {}
        Err(crate::device_caps::CapError::Unsupported(why)) => {
            eprintln!("SKIP: this hardware cannot inject input: {why}");
            return;
        }
        Err(other) => panic!("typing was refused: {other}"),
    }
    let (typed, _) = wait_for_screen(&conn, Duration::from_secs(5), |s| {
        contains_run(s, TYPED_CODES)
    });
    println!(
        "screen at ${:04X}; typed text {}",
        screen_base(&conn),
        if typed { "appeared" } else { "did NOT appear" }
    );
    assert!(
        typed,
        "injected keys never showed up on the displayed screen"
    );

    // Tidy up through a named, non-printing key — the kind the old
    // keyboard-buffer poke could not express.
    let deletes: Vec<InputEvent> = (0..TYPED.len())
        .map(|_| InputEvent::Keyboard {
            inputs: vec!["inst_del".to_string()],
            transition: Transition::Tap,
        })
        .collect();
    block_on(crate::api_315::send_input(&host, pw.as_deref(), &deletes))
        .expect("DEL taps were refused");
    let (gone, _) = wait_for_screen(&conn, Duration::from_secs(5), |s| {
        !contains_run(s, TYPED_CODES)
    });
    assert!(gone, "injected DEL did not remove the typed text");
    println!("injected DEL removed the typed text");
}

/// Drives the app's own stream-control path over the documented REST routes
/// only (no port-64 fallback to mask a failure) and checks the stream by its
/// effect: video packets arrive after `start`, and stop arriving after `stop`.
///
/// "The device answered 200" is not the assertion — a 200 with no packets
/// would be exactly the failure a user sees as a black stream window.
#[test]
#[ignore = "DESTRUCTIVE: redirects, then stops, the device's video stream. Needs Ultimate 64-class hardware. Set U64_TEST_DESTRUCTIVE=1"]
fn live_rest_stream_start_delivers_video_and_stop_silences_it() {
    use crate::settings::StreamControlMethod::RestOnly;
    use std::net::UdpSocket;
    const VIDEO: u8 = 0x20;

    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    let pw = test_password();

    let my_ip = crate::net_utils::get_local_ip().expect("no local IP to receive the stream on");
    let socket = UdpSocket::bind("0.0.0.0:0").expect("bind UDP");
    let port = socket.local_addr().unwrap().port();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    // Datagrams seen within `window`, counting only those from the device.
    let count_packets = |window: Duration| {
        let deadline = std::time::Instant::now() + window;
        let mut buf = [0u8; 2048];
        let mut seen = 0u32;
        let mut last_len = 0;
        while std::time::Instant::now() < deadline {
            if let Ok((len, from)) = socket.recv_from(&mut buf) {
                if from.ip().to_string() == host {
                    seen += 1;
                    last_len = len;
                }
            }
        }
        (seen, last_len)
    };

    let (idle, _) = count_packets(Duration::from_millis(500));
    assert_eq!(idle, 0, "packets arriving before the stream was started");

    crate::stream_control::send_stream_command(&host, &my_ip, port, VIDEO, pw.as_deref(), RestOnly)
        .expect("REST streams/video:start was refused");
    let (streaming, len) = count_packets(Duration::from_secs(1));

    // Stop before asserting, so a failure cannot leave the device streaming.
    let stopped = crate::stream_control::send_stop_command(&host, VIDEO, pw.as_deref(), RestOnly);
    // Let datagrams already in flight drain before judging silence.
    count_packets(Duration::from_millis(500));
    let (after_stop, _) = count_packets(Duration::from_secs(1));
    println!(
        "to {my_ip}:{port}: {streaming} video packets in 1s ({len} bytes each), {after_stop} in the 1s after stop"
    );

    stopped.expect("REST streams/video:stop was refused");
    assert!(streaming > 100, "start was accepted but no video arrived");
    assert_eq!(after_stop, 0, "stop was accepted but video kept arriving");

    // Documented as safe to call unconditionally; the app relies on it by
    // sending a stop before every start.
    crate::stream_control::send_stop_command(&host, VIDEO, pw.as_deref(), RestOnly)
        .expect("stopping an already-stopped stream must not be an error");
}

/// Firmware 3.16 sends its palette on the video port when asked to, at once and
/// then every second.
#[test]
#[ignore = "DESTRUCTIVE: redirects, then stops, the device's video stream. Needs Ultimate 64-class hardware on firmware 3.16+. Set U64_TEST_DESTRUCTIVE=1"]
fn live_video_stream_reports_the_device_palette() {
    use crate::settings::StreamControlMethod::RestOnly;
    const VIDEO: u8 = 0x20;

    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    let pw = test_password();

    let my_ip = crate::net_utils::get_local_ip().expect("no local IP to receive the stream on");
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("bind UDP");
    let port = socket.local_addr().unwrap().port();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();

    let start = crate::stream_control::start_video_with_palette(&host, &my_ip, port, pw.as_deref());
    match &start {
        // Firmware without palette packets answers 400 and leaves its streams
        // alone, so there is nothing here to test. Skip rather than fail: every
        // other live test skips when its precondition is absent, and failing
        // would make a perfectly healthy older device look like a broken build.
        crate::stream_control::PaletteStart::Unsupported => {
            eprintln!("SKIP: {host} has no palette parameter — needs firmware 3.16+");
            return;
        }
        // A request that never landed is a real failure and must say so, which
        // is the distinction a bare bool could not make.
        crate::stream_control::PaletteStart::Failed(e) => {
            panic!("could not ask {host} for palette packets: {e}")
        }
        crate::stream_control::PaletteStart::Started => {}
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(3500);
    let mut buf = [0u8; 2048];
    let (mut palettes, mut video) = (Vec::new(), 0u32);
    while std::time::Instant::now() < deadline {
        if let Ok((len, _)) = socket.recv_from(&mut buf) {
            if crate::palette::is_stream_packet(&buf[..len]) {
                palettes.push(crate::palette::parse_stream_packet(&buf[..len]));
            } else {
                video += 1;
            }
        }
    }
    let _ = crate::stream_control::send_stop_command(&host, VIDEO, pw.as_deref(), RestOnly);

    println!("{video} video packets, palettes: {palettes:02X?}");
    assert!(video > 100, "no video arrived");
    assert!(palettes.len() >= 3, "the palette is not repeated");
    assert!(palettes.iter().all(Option::is_some), "unknown format");
}

/// The link classifier against the real device: the same unit answers on two
/// addresses, one per interface, and only the wired one carries video.
#[test]
#[ignore = "requires the device on the local segment; set U64_TEST_HOST=<ip>"]
fn live_link_kind_matches_the_interface_in_use() {
    let host = host_or_skip!();
    let _serial = device_lock();
    let conn = connect(&host, test_password());
    let info = on_device(&conn, |d| d.info()).expect("info() failed");

    // The crate's DeviceInfo predates these fields, so read them from the raw
    // endpoint rather than adding a dependency on a newer crate shape.
    let url = format!("{}/v1/info", host_url(&host));
    let body = block_on(async move {
        reqwest::get(&url)
            .await
            .expect("info")
            .text()
            .await
            .expect("body")
    });
    let json: serde_json::Value = serde_json::from_str(&body).expect("json");
    let eth = json["ethernet_mac"].as_str();
    let wifi = json["wifi_mac"].as_str();

    let peer = crate::link_kind::arp_lookup(&host);
    let kind = crate::link_kind::classify(peer, eth, wifi);
    println!(
        "{} on {} -> {:?} (eth {:?}, wifi {:?})",
        info.product, host, kind, eth, wifi
    );

    if eth.is_none() && wifi.is_none() {
        assert_eq!(kind, crate::link_kind::LinkKind::Unknown);
        return;
    }
    assert_ne!(
        kind,
        crate::link_kind::LinkKind::Unknown,
        "a device on the local segment reporting MACs should classify"
    );
}

// ── Drive ROM / DNP / bus timing (firmware 3.14e and newer) ─────────────────

/// `machine:measure` on hardware whose FPGA build has no measurement block
/// answers 501, and that is the usual case on the cartridges. The call must
/// come back as `Unsupported` rather than an error, and a capture — where one
/// is possible — must look like the VCD the firmware claims to send.
#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_bus_measure_either_captures_or_says_it_cannot() {
    let host = host_or_skip!();
    let _serial = device_lock();

    let measurement = block_on(crate::api::measure_bus_timing_async(
        &host_url(&host),
        test_password().as_deref(),
    ))
    .expect("the 501 path must come back as Unsupported, not an error");

    match measurement {
        crate::api::BusMeasurement::Unsupported => {
            println!(
                "{host}: no bus-measurement block in this FPGA build \
                 (also the case on an Ultimate 64-II, FPGA 126)"
            );
        }
        crate::api::BusMeasurement::Vcd(vcd) => {
            assert!(!vcd.is_empty(), "a capture must carry samples");
            let head = String::from_utf8_lossy(&vcd[..vcd.len().min(512)]).to_string();
            // The firmware renders VCD text and stamps it with the product's
            // FPGA clock period; anything else means we mis-read the response.
            assert!(
                head.contains("$timescale"),
                "not VCD text — first bytes were {head:?}"
            );
            let ns = ["20 ns", "16 ns", "15 ns"];
            assert!(
                ns.iter().any(|t| head.contains(t)),
                "timescale is not one of the documented FPGA clock periods: {head:?}"
            );
            println!("{host}: captured {} bytes of VCD", vcd.len());
        }
    }
}

/// Remove a scratch file from the device, ignoring the case where it was never
/// there.
///
/// The `files:create_*` calls open with `FA_CREATE_NEW` and answer
/// `FILE EXISTS` for a path that is already taken, so a test that leaves its
/// output behind passes exactly once and then fails for the rest of time.
/// There is no REST delete, so this goes over FTP — and a failure here is not
/// the test's subject, so it is ignored.
fn remove_device_scratch(host: &str, path: &str) {
    let progress = Arc::new(Mutex::new(None));
    let _ = block_on(crate::ftp_ops::delete_ftp(
        host.to_string(),
        vec![(path.to_string(), false)],
        test_password(),
        progress,
    ));
}

/// The one `load_rom` failure that leaves the drive alone: a path the device
/// cannot open. `load_dos_from_file` bails before it has transferred anything,
/// so no ROM is written and no reset happens.
///
/// There is deliberately no live test for a wrong-*sized* image. The firmware
/// copies whatever it managed to read into the drive's ROM window and resets
/// the drive into it *before* deciding the size was wrong, so probing that
/// would leave the drive running a half-image until it was reloaded. That is
/// exactly what the local size check in `api::upload_drive_rom_async` exists to
/// prevent, and it is covered by unit test instead.
#[test]
#[ignore = "requires a real Ultimate64; set U64_TEST_HOST=<ip>"]
fn live_drive_rom_reports_a_path_it_cannot_open() {
    let host = host_or_skip!();
    let _serial = device_lock();

    let err = block_on(crate::api::load_drive_rom_async(
        &host_url(&host),
        "a",
        "/Temp/no-such-rom-9f3a.rom",
        test_password().as_deref(),
    ))
    .expect_err("a missing ROM path must not report success");

    // The device answers 404 "Cannot open file"; the app has to name that
    // rather than relay a bare code.
    assert!(err.contains("Drive A ROM:"), "got {err:?}");
    assert!(err.contains("cannot open"), "got {err:?}");
    println!("{host}: {err}");
}

/// Both routes to `load_rom`, exercised with the drive's *own* configured ROM.
///
/// Reading the name out of `/v1/drives` first makes the test safe by
/// construction: whichever ROM Drive A is set up with is the one put back, so a
/// run cannot leave the drive running something else. The firmware's stock
/// images live in `/flash/roms`.
#[test]
#[ignore = "DESTRUCTIVE: resets Drive A into its own ROM. Set U64_TEST_DESTRUCTIVE=1"]
fn live_drive_rom_loads_from_the_device_and_from_an_upload() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");
    let pw = test_password();

    // Whatever Drive A already runs. Anything else risks leaving the drive on a
    // DOS it was not configured for.
    let drives = retry(|| {
        block_on(async {
            let client = crate::net_utils::build_device_client(10)?;
            let req = crate::net_utils::with_password(
                client.get(format!("{}/v1/drives", host_url(&host))),
                pw.as_deref(),
            );
            let resp = req.send().await.map_err(|e| e.to_string())?;
            resp.text().await.map_err(|e| e.to_string())
        })
    })
    .expect("could not read the drive list");

    let Some(rom) = drives
        .split("\"rom\"")
        .nth(1)
        .and_then(|tail| tail.split('"').nth(1))
        .filter(|r| r.ends_with(".rom"))
    else {
        eprintln!("SKIP: {host} does not report a ROM for Drive A");
        return;
    };
    let path = format!("/flash/roms/{rom}");

    // Route one: a path already on the device.
    let msg = block_on(crate::api::load_drive_rom_async(
        &host_url(&host),
        "a",
        &path,
        pw.as_deref(),
    ))
    .unwrap_or_else(|e| panic!("load_rom from {path} failed: {e}"));
    assert!(msg.contains("Drive A"), "got {msg:?}");

    // Route two: the same image in the request body, which is what the drive
    // strip's button does. Fetched over FTP because there is no REST read.
    let data = match block_on(crate::ftp_ops::download_file_ftp_preview(
        host.clone(),
        path.clone(),
        pw.clone(),
    )) {
        Ok((_name, bytes)) => bytes,
        Err(e) => {
            eprintln!("SKIP: could not read {path} over FTP ({e})");
            return;
        }
    };
    assert!(
        crate::api::is_valid_drive_rom_size(data.len()),
        "{path} is {} bytes — the device offered a ROM the firmware would refuse",
        data.len()
    );

    let msg = block_on(crate::api::upload_drive_rom_async(
        &host_url(&host),
        "a",
        rom,
        data,
        pw.as_deref(),
    ))
    .unwrap_or_else(|e| panic!("uploading {rom} failed: {e}"));
    assert!(msg.contains(rom), "got {msg:?}");
    println!("{host}: loaded {rom} into Drive A from the device and from an upload");
}

/// The two ways the app makes a blank D64 must produce the same disk.
///
/// There are two implementations — `disk_image::build_blank_d64` for firmware
/// without the create API, and the device's own formatter for firmware with it
/// — and which one runs depends on the device, not on anything the user
/// chooses. If they drift, the same dialog quietly yields different disks.
///
/// They did drift: the local builder left the directory track's BAM entry
/// zeroed, wrote 0x00 where the format marker goes, left the trailing filler as
/// zeros, and the device never received the ID at all. This compares every byte
/// so that cannot happen again silently.
#[test]
#[ignore = "DESTRUCTIVE: writes a .d64 to the device. Set U64_TEST_DESTRUCTIVE=1"]
fn live_device_and_local_d64_formatters_agree() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");

    let caps = block_on(crate::api_315::probe_api(&host, test_password().as_deref()));
    if caps != Ok(true) {
        eprintln!("SKIP: {host} has no files:create_* API — needs firmware 3.15+");
        return;
    }
    const PATH: &str = "/Temp/u64mgr-cmp.d64";
    const NAME: &str = "CMPDISK";
    const ID: &str = "01 2A";
    let pw = test_password();
    remove_device_scratch(&host, PATH);

    // Exactly what the app sends from the create dialog, ID included.
    block_on(crate::api_315::create_disk_image(
        &host,
        pw.as_deref(),
        PATH,
        crate::api_315::DiskKind::D64 { tracks: None },
        Some(&format!("{NAME},01")),
    ))
    .expect("create_d64 failed");

    let (_n, from_device) = block_on(crate::ftp_ops::download_file_ftp_preview(
        host.clone(),
        PATH.to_string(),
        pw.clone(),
    ))
    .expect("could not read the image back over FTP");
    remove_device_scratch(&host, PATH);

    let from_app = crate::disk_image::build_blank_d64(NAME, ID);
    assert_eq!(
        from_app.len(),
        from_device.len(),
        "image sizes differ: app {} vs device {}",
        from_app.len(),
        from_device.len()
    );

    let differing: Vec<usize> = from_app
        .iter()
        .zip(from_device.iter())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i)
        .collect();

    assert!(
        differing.is_empty(),
        "the two formatters disagree at {} byte(s); first few: {:?}",
        differing.len(),
        differing
            .iter()
            .take(8)
            .map(|&i| format!(
                "@0x{:05X} app={:02X} dev={:02X}",
                i, from_app[i], from_device[i]
            ))
            .collect::<Vec<_>>()
    );
    println!("{host}: both formatters produce byte-identical 35-track D64 images");
}

/// DNP is the one create format with no local fallback, and the firmware
/// requires its `tracks` argument. Formats a small partition in `/Temp`, which
/// the device treats as scratch space.
#[test]
#[ignore = "DESTRUCTIVE: writes a .dnp to the device. Set U64_TEST_DESTRUCTIVE=1"]
fn live_create_dnp_partition() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");

    let caps = block_on(crate::api_315::probe_api(&host, test_password().as_deref()));
    if caps != Ok(true) {
        eprintln!("SKIP: {host} has no files:create_* API — needs firmware 3.15+");
        return;
    }

    const PATH: &str = "/Temp/u64mgr-test.dnp";
    remove_device_scratch(&host, PATH);

    // One track: the smallest partition the format allows, so the device
    // spends as little time formatting as possible.
    let written = block_on(crate::api_315::create_disk_image(
        &host,
        test_password().as_deref(),
        PATH,
        crate::api_315::DiskKind::Dnp { tracks: 1 },
        Some("TESTDNP"),
    ))
    .expect("create_dnp failed");

    // A track is 256 sectors of 256 bytes. The firmware reports what it wrote,
    // which is the only confirmation that `tracks` was honoured rather than
    // ignored.
    assert_eq!(
        written,
        64 * 1024,
        "a 1-track DNP should be exactly 64 KB; the device reported {written}"
    );
    println!("{host}: formatted a 1-track DNP ({written} bytes)");
    remove_device_scratch(&host, PATH);
}

/// The 40-track D64 is the other format that only the device can make. It
/// differs from a plain D64 by five tracks of 17 sectors — 21,760 bytes.
#[test]
#[ignore = "DESTRUCTIVE: writes a .d64 to the device. Set U64_TEST_DESTRUCTIVE=1"]
fn live_create_40_track_d64() {
    let host = host_or_skip!();
    let _serial = device_lock();
    require_flag!("U64_TEST_DESTRUCTIVE", "state-changing tests");

    let caps = block_on(crate::api_315::probe_api(&host, test_password().as_deref()));
    if caps != Ok(true) {
        eprintln!("SKIP: {host} has no files:create_* API — needs firmware 3.15+");
        return;
    }
    let pw = test_password();
    const STD: &str = "/Temp/u64mgr-35.d64";
    const EXT: &str = "/Temp/u64mgr-40.d64";
    remove_device_scratch(&host, STD);
    remove_device_scratch(&host, EXT);

    let standard = block_on(crate::api_315::create_disk_image(
        &host,
        pw.as_deref(),
        STD,
        crate::api_315::DiskKind::D64 { tracks: None },
        Some("TEST35"),
    ))
    .expect("create_d64 (default tracks) failed");

    let extended = block_on(crate::api_315::create_disk_image(
        &host,
        pw.as_deref(),
        EXT,
        crate::api_315::DiskKind::D64 { tracks: Some(40) },
        Some("TEST40"),
    ))
    .expect("create_d64 tracks=40 failed");

    // If `tracks` were being dropped, both would come back the same size —
    // which is precisely the failure this test exists to catch.
    assert!(
        extended > standard,
        "tracks=40 produced {extended} bytes, no more than the default's {standard}"
    );
    assert_eq!(
        extended - standard,
        5 * 17 * 256,
        "five extra tracks of 17 sectors is 21,760 bytes; got {}",
        extended - standard
    );
    println!("{host}: 35-track D64 = {standard} bytes, 40-track = {extended} bytes");
    remove_device_scratch(&host, STD);
    remove_device_scratch(&host, EXT);
}
