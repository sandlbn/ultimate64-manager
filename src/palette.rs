//! Host-side VIC-II palette: the 16 RGB colours every VIC colour index is
//! mapped to when the app turns stream data into pixels.
//!
//! The default is [`C64_PALETTE`]. A custom palette can be loaded from a VICE
//! `.vpl` file (the format C64 Stream and VICE use) and replaces the default
//! everywhere the app colours VIC data: the live video stream (both the GPU
//! shader and the compatibility renderer receive RGBA produced from it),
//! screenshots, the REST screenshot fallback, the Ultimate menu view and the
//! test pattern.
//!
//! A device with firmware 3.16 can also report the palette it is showing, as
//! extra packets on the video stream (see [`parse_stream_packet`]). While
//! [`set_follow_device`] is on, that one takes precedence over the chosen one.
//!
//! The active palette is process-wide. A generation counter lets the video
//! stream thread notice a change and rebuild its lookup table without taking a
//! lock per packet.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockReadGuard};

use crate::video_scaling::C64_PALETTE;

/// 16 colours, `[r, g, b]` each, in VIC colour-index order.
pub type Palette = [[u8; 3]; 16];

/// Where the active palette comes from.
struct Source {
    /// Built-in or `.vpl` palette picked in the app.
    chosen: Palette,
    /// Last palette the device reported on the video stream.
    device: Option<Palette>,
    /// Whether `device` takes precedence over `chosen`.
    follow_device: bool,
}

impl Source {
    const fn new() -> Self {
        Self {
            chosen: C64_PALETTE,
            device: None,
            follow_device: false,
        }
    }

    fn active(&self) -> Palette {
        match self.device {
            Some(p) if self.follow_device => p,
            _ => self.chosen,
        }
    }
}

static SOURCE: RwLock<Source> = RwLock::new(Source::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn source() -> RwLockReadGuard<'static, Source> {
    SOURCE.read().unwrap_or_else(|e| e.into_inner())
}

/// Change the source, and bump the generation only if the active palette is a
/// different one afterwards: the device repeats its palette every second, and
/// a repeat must not make the stream thread rebuild its table.
fn update_source(change: impl FnOnce(&mut Source)) {
    let mut source = SOURCE.write().unwrap_or_else(|e| e.into_inner());
    let before = source.active();
    change(&mut source);
    if source.active() != before {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// The palette currently in use.
pub fn active() -> Palette {
    source().active()
}

/// RGB for one VIC colour index (only the low nibble is used).
pub fn color(idx: usize) -> [u8; 3] {
    active()[idx & 0x0F]
}

/// Bumped whenever the active palette changes; lets long-running consumers detect changes
/// cheaply.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Set the palette chosen in the app. It is the active one unless the device's
/// palette is followed and known.
pub fn set_chosen(palette: Palette) {
    update_source(|s| s.chosen = palette);
}

/// Record the palette the device reported, or forget it with `None`.
pub fn set_device(palette: Option<Palette>) {
    update_source(|s| s.device = palette);
}

/// Whether the device has reported a palette on the current stream.
pub fn device_known() -> bool {
    source().device.is_some()
}

/// Let the palette reported by the device take precedence over the chosen one.
pub fn set_follow_device(follow: bool) {
    update_source(|s| s.follow_device = follow);
}

/// Whether the device's palette is followed.
pub fn follows_device() -> bool {
    source().follow_device
}

/// Whether a datagram on the video port is a palette packet rather than video.
///
/// Told by the `encoding` header field alone (0 = video, 1 = palette), so a
/// palette packet of an unexpected shape is still never drawn as pixels.
pub fn is_stream_packet(data: &[u8]) -> bool {
    data.get(10..12) == Some(&[1, 0])
}

/// Decode a palette packet of the video stream (firmware 3.16, sent when the
/// stream was started with `palette=1`).
///
/// 60 bytes: a video header with the reserved line number 239, 384 pixels per
/// line, one palette, 4 bits per colour index and encoding 1, then 16 x RGB.
pub fn parse_stream_packet(data: &[u8]) -> Option<Palette> {
    const HEADER: usize = 12;
    // Bytes 4..12: line, pixels per line, palettes, bits per pixel, encoding.
    const FORMAT: [u8; 8] = [239, 0, 0x80, 0x01, 1, 4, 1, 0];

    if data.len() != HEADER + 16 * 3 || data[4..HEADER] != FORMAT {
        return None;
    }
    let mut palette = [[0u8; 3]; 16];
    for (color, rgb) in palette.iter_mut().zip(data[HEADER..].chunks_exact(3)) {
        color.copy_from_slice(rgb);
    }
    Some(palette)
}

/// A palette that ships with the app, selectable without a `.vpl` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinPalette {
    /// Stable key stored in settings.
    pub id: &'static str,
    pub name: &'static str,
    pub colors: Palette,
}

impl std::fmt::Display for BuiltinPalette {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// Id of the palette used when nothing else is chosen ([`C64_PALETTE`]).
pub const DEFAULT_ID: &str = "pepto";

/// Built-in palettes, default first. Greyscale and green monitor are the
/// default's luminance (Rec. 601), useful to see a palette change at a glance.
pub const BUILTINS: [BuiltinPalette; 9] = [
    BuiltinPalette {
        id: DEFAULT_ID,
        name: "Pepto (default)",
        colors: C64_PALETTE,
    },
    BuiltinPalette {
        id: "colodore",
        name: "Colodore",
        colors: [
            [0x00, 0x00, 0x00],
            [0xFF, 0xFF, 0xFF],
            [0x81, 0x33, 0x38],
            [0x75, 0xCE, 0xC8],
            [0x8E, 0x3C, 0x97],
            [0x56, 0xAC, 0x4D],
            [0x2E, 0x2C, 0x9B],
            [0xED, 0xF1, 0x71],
            [0x8E, 0x50, 0x29],
            [0x55, 0x38, 0x00],
            [0xC4, 0x6C, 0x71],
            [0x4A, 0x4A, 0x4A],
            [0x7B, 0x7B, 0x7B],
            [0xA9, 0xFF, 0x9F],
            [0x70, 0x6D, 0xEB],
            [0xB2, 0xB2, 0xB2],
        ],
    },
    BuiltinPalette {
        id: "greyscale",
        name: "Greyscale",
        colors: [
            [0x00, 0x00, 0x00],
            [0xFF, 0xFF, 0xFF],
            [0x44, 0x44, 0x44],
            [0x96, 0x96, 0x96],
            [0x54, 0x54, 0x54],
            [0x75, 0x75, 0x75],
            [0x35, 0x35, 0x35],
            [0xB8, 0xB8, 0xB8],
            [0x54, 0x54, 0x54],
            [0x35, 0x35, 0x35],
            [0x75, 0x75, 0x75],
            [0x44, 0x44, 0x44],
            [0x6C, 0x6C, 0x6C],
            [0xB8, 0xB8, 0xB8],
            [0x6C, 0x6C, 0x6C],
            [0x95, 0x95, 0x95],
        ],
    },
    BuiltinPalette {
        id: "green",
        name: "Green monitor",
        colors: [
            [0x00, 0x00, 0x00],
            [0x33, 0xFF, 0x33],
            [0x0E, 0x44, 0x0E],
            [0x1E, 0x96, 0x1E],
            [0x11, 0x54, 0x11],
            [0x17, 0x75, 0x17],
            [0x0B, 0x35, 0x0B],
            [0x25, 0xB8, 0x25],
            [0x11, 0x54, 0x11],
            [0x0B, 0x35, 0x0B],
            [0x17, 0x75, 0x17],
            [0x0E, 0x44, 0x0E],
            [0x16, 0x6C, 0x16],
            [0x25, 0xB8, 0x25],
            [0x16, 0x6C, 0x16],
            [0x1E, 0x95, 0x1E],
        ],
    },
    BuiltinPalette {
        id: "amber",
        name: "Amber monitor",
        colors: [
            [0x00, 0x00, 0x00],
            [0xFF, 0xB0, 0x00],
            [0x44, 0x2F, 0x00],
            [0x96, 0x68, 0x00],
            [0x54, 0x3A, 0x00],
            [0x75, 0x51, 0x00],
            [0x35, 0x25, 0x00],
            [0xB8, 0x7F, 0x00],
            [0x54, 0x3A, 0x00],
            [0x35, 0x25, 0x00],
            [0x75, 0x51, 0x00],
            [0x44, 0x2F, 0x00],
            [0x6C, 0x4B, 0x00],
            [0xB8, 0x7F, 0x00],
            [0x6C, 0x4B, 0x00],
            [0x95, 0x67, 0x00],
        ],
    },
    BuiltinPalette {
        id: "white",
        name: "Paper-white monitor",
        colors: [
            [0x00, 0x00, 0x00],
            [0xEB, 0xF2, 0xFF],
            [0x3F, 0x41, 0x44],
            [0x8A, 0x8E, 0x96],
            [0x4E, 0x50, 0x54],
            [0x6C, 0x6F, 0x75],
            [0x31, 0x32, 0x35],
            [0xAA, 0xAF, 0xB8],
            [0x4D, 0x50, 0x54],
            [0x31, 0x33, 0x35],
            [0x6C, 0x6F, 0x75],
            [0x3F, 0x41, 0x44],
            [0x64, 0x66, 0x6C],
            [0xAA, 0xAF, 0xB8],
            [0x64, 0x67, 0x6C],
            [0x89, 0x8D, 0x95],
        ],
    },
    BuiltinPalette {
        id: "c1702",
        name: "Commodore 1702 (look)",
        colors: [
            [0x06, 0x06, 0x06],
            [0xF9, 0xF1, 0xE0],
            [0x66, 0x3A, 0x2D],
            [0x75, 0x9C, 0x9B],
            [0x6D, 0x41, 0x74],
            [0x5D, 0x86, 0x44],
            [0x39, 0x2C, 0x67],
            [0xB5, 0xBC, 0x6B],
            [0x6D, 0x4F, 0x2A],
            [0x45, 0x3A, 0x0B],
            [0x95, 0x66, 0x54],
            [0x47, 0x45, 0x40],
            [0x6D, 0x6A, 0x62],
            [0x9C, 0xC5, 0x7B],
            [0x6D, 0x5E, 0x9A],
            [0x94, 0x90, 0x85],
        ],
    },
    BuiltinPalette {
        id: "c1084s",
        name: "Commodore 1084S (look)",
        colors: [
            [0x00, 0x00, 0x00],
            [0xFF, 0xFF, 0xFF],
            [0x6A, 0x30, 0x21],
            [0x6A, 0xA9, 0xB9],
            [0x71, 0x35, 0x8C],
            [0x51, 0x91, 0x38],
            [0x2F, 0x1F, 0x81],
            [0xBC, 0xCE, 0x65],
            [0x71, 0x4B, 0x18],
            [0x40, 0x34, 0x00],
            [0xA1, 0x63, 0x53],
            [0x3F, 0x3F, 0x3F],
            [0x6A, 0x6A, 0x6A],
            [0x98, 0xDC, 0x7E],
            [0x6A, 0x5A, 0xC2],
            [0x97, 0x97, 0x97],
        ],
    },
    BuiltinPalette {
        id: "a1081",
        name: "Amiga 1081 (look)",
        colors: [
            [0x00, 0x00, 0x00],
            [0xF5, 0xFA, 0xFF],
            [0x67, 0x35, 0x28],
            [0x68, 0xA2, 0xB5],
            [0x6D, 0x39, 0x8B],
            [0x52, 0x8D, 0x3E],
            [0x33, 0x26, 0x80],
            [0xB1, 0xC4, 0x68],
            [0x6D, 0x4D, 0x20],
            [0x42, 0x38, 0x00],
            [0x97, 0x64, 0x56],
            [0x41, 0x43, 0x44],
            [0x68, 0x6A, 0x6C],
            [0x91, 0xD0, 0x7F],
            [0x68, 0x5B, 0xBC],
            [0x8F, 0x92, 0x95],
        ],
    },
];

/// Look up a built-in palette by its settings id.
pub fn builtin(id: &str) -> Option<&'static BuiltinPalette> {
    BUILTINS.iter().find(|p| p.id == id)
}

/// Lookup table from a packed stream byte (two 4-bit pixels) to two RGBA
/// pixels: the low nibble is the left pixel, the high nibble the right one.
pub fn build_packed_lut(palette: &Palette) -> Vec<[u8; 8]> {
    (0..256usize)
        .map(|i| {
            let c_hi = &palette[(i >> 4) & 0x0F];
            let c_lo = &palette[i & 0x0F];
            [
                c_lo[0], c_lo[1], c_lo[2], 255, c_hi[0], c_hi[1], c_hi[2], 255,
            ]
        })
        .collect()
}

/// Read and parse a `.vpl` file.
pub fn load_vpl_file(path: &Path) -> Result<Palette, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("Cannot read {}: {}", path.display(), e))?;
    parse_vpl(&String::from_utf8_lossy(&bytes))
}

/// Parse a VICE palette (`.vpl`).
///
/// The format is plain text: `#` starts a comment (whole-line or trailing),
/// blank lines are ignored, and each remaining line is one colour as
/// `RR GG BB` in hex, optionally followed by a fourth "dither" column that is
/// irrelevant here and ignored. Exactly 16 colours are required. CRLF line
/// endings and a UTF-8 BOM are accepted.
pub fn parse_vpl(text: &str) -> Result<Palette, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut colors: Vec<[u8; 3]> = Vec::with_capacity(16);

    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields.len() > 4 {
            return Err(format!(
                "Line {}: expected \"RR GG BB [dither]\", found \"{}\"",
                lineno + 1,
                line
            ));
        }
        let mut rgb = [0u8; 3];
        for (i, f) in fields.iter().enumerate() {
            let v = parse_hex_byte(f).ok_or_else(|| {
                format!("Line {}: \"{}\" is not a hex value 00-FF", lineno + 1, f)
            })?;
            if i < 3 {
                rgb[i] = v;
            }
        }
        if colors.len() == 16 {
            return Err("More than 16 colours in palette".to_string());
        }
        colors.push(rgb);
    }

    if colors.len() != 16 {
        return Err(format!("Expected 16 colours, found {}", colors.len()));
    }
    let mut out = [[0u8; 3]; 16];
    out.copy_from_slice(&colors);
    Ok(out)
}

fn parse_hex_byte(s: &str) -> Option<u8> {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .or_else(|| s.strip_prefix('$'))
        .unwrap_or(s);
    if s.is_empty() || s.len() > 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(s, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vpl_from(palette: &Palette) -> String {
        palette
            .iter()
            .map(|c| format!("{:02X} {:02X} {:02X}\n", c[0], c[1], c[2]))
            .collect()
    }

    fn stream_packet(palette: &Palette) -> Vec<u8> {
        let mut p = vec![7, 0, 0, 0, 239, 0, 0x80, 0x01, 1, 4, 1, 0];
        p.extend(palette.iter().flatten());
        p
    }

    #[test]
    fn a_stream_packet_carries_the_palette_in_index_order() {
        let colors = BUILTINS[1].colors;
        let packet = stream_packet(&colors);
        assert_eq!(packet.len(), 60);
        assert!(is_stream_packet(&packet));
        assert_eq!(parse_stream_packet(&packet), Some(colors));
    }

    #[test]
    fn video_and_damaged_packets_are_not_a_palette() {
        // Video on the packet that starts nearest the reserved line.
        let mut video = vec![0u8; 780];
        video[4..12].copy_from_slice(&[236, 0, 0x80, 0x01, 4, 4, 0, 0]);
        assert!(!is_stream_packet(&video));
        assert_eq!(parse_stream_packet(&video), None);

        let good = stream_packet(&C64_PALETTE);
        assert_eq!(parse_stream_packet(&good[..59]), None);
        assert_eq!(parse_stream_packet(&[]), None);
        assert!(!is_stream_packet(&good[..11]));

        // An unknown shape is not used, but still recognised as not video.
        let mut two_palettes = good.clone();
        two_palettes[8] = 2;
        assert_eq!(parse_stream_packet(&two_palettes), None);
        assert!(is_stream_packet(&two_palettes));
    }

    #[test]
    fn the_device_palette_wins_only_while_followed_and_known() {
        let device = BUILTINS[2].colors;
        let mut s = Source::new();
        s.device = Some(device);
        assert_eq!(s.active(), C64_PALETTE, "not followed");
        s.follow_device = true;
        assert_eq!(s.active(), device);
        s.device = None;
        assert_eq!(s.active(), C64_PALETTE, "falls back to the chosen one");
    }

    #[test]
    fn builtins_have_unique_ids_and_default_first() {
        assert_eq!(BUILTINS[0].id, DEFAULT_ID);
        assert_eq!(BUILTINS[0].colors, C64_PALETTE);
        for (i, a) in BUILTINS.iter().enumerate() {
            assert_eq!(builtin(a.id), Some(a));
            for b in &BUILTINS[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(a.colors, b.colors, "{} duplicates {}", a.name, b.name);
            }
        }
        assert!(builtin("nope").is_none());
    }

    /// Built-ins must survive a trip through the VPL format, so they can be
    /// exported or compared with VICE's files.
    #[test]
    fn builtins_round_trip_through_vpl() {
        for p in &BUILTINS {
            assert_eq!(parse_vpl(&vpl_from(&p.colors)).unwrap(), p.colors);
        }
    }

    #[test]
    fn round_trips_default_palette() {
        assert_eq!(parse_vpl(&vpl_from(&C64_PALETTE)).unwrap(), C64_PALETTE);
    }

    #[test]
    fn accepts_comments_blank_lines_dither_and_crlf() {
        let mut text = String::from("\u{feff}#\r\n# Test palette\r\n#\r\n\r\n");
        for (i, c) in C64_PALETTE.iter().enumerate() {
            text.push_str(&format!(
                "  {:02x}\t{:02X}  {:02X} {}   # colour {}\r\n",
                c[0],
                c[1],
                c[2],
                i % 16 / 4,
                i
            ));
            if i == 7 {
                text.push_str("\r\n   \r\n# halfway\r\n");
            }
        }
        assert_eq!(parse_vpl(&text).unwrap(), C64_PALETTE);
    }

    #[test]
    fn rejects_wrong_count() {
        let full = vpl_from(&C64_PALETTE);
        let fifteen: String = full.lines().take(15).map(|l| format!("{l}\n")).collect();
        assert!(parse_vpl(&fifteen).unwrap_err().contains("found 15"));
        let seventeen = format!("{full}00 00 00\n");
        assert!(parse_vpl(&seventeen).is_err());
        assert!(parse_vpl("").is_err());
        assert!(parse_vpl("# only a comment\n").is_err());
    }

    #[test]
    fn rejects_bad_hex_and_bad_shape() {
        let mut lines: Vec<String> = vpl_from(&C64_PALETTE).lines().map(String::from).collect();
        let base = lines.clone();

        lines[3] = "00 GG 00".into();
        assert!(parse_vpl(&lines.join("\n")).unwrap_err().contains("Line 4"));

        lines = base.clone();
        lines[0] = "100 00 00".into();
        assert!(parse_vpl(&lines.join("\n")).is_err());

        lines = base.clone();
        lines[0] = "00 00".into();
        assert!(parse_vpl(&lines.join("\n")).is_err());

        lines = base.clone();
        lines[0] = "00 00 00 0 00".into();
        assert!(parse_vpl(&lines.join("\n")).is_err());

        lines = base;
        lines[0] = "-1 00 00".into();
        assert!(parse_vpl(&lines.join("\n")).is_err());
    }

    /// Real palettes shipped with Islands Ultimate (GitHub issue #186).
    #[test]
    fn parses_islands_ultimate_palettes() {
        const DUNGEON: &str = "#\n# C64 Ultimate palette: Dungeon\n#\n\n\
24 24 24\n00 00 00\n4A 44 93\nAA 32 3D\n26 53 42\n55 56 77\n76 56 44\nA9 66 55\n\
84 73 D9\n89 77 99\n31 99 AA\n53 87 5C\nE8 94 54\nB4 CC F1\nFF DD 98\nFF FF FF\n";
        const ISLAND: &str = "#\n# C64 Ultimate palette: Island\n#\n\n\
00 00 00\n43 33 22\n4A 44 93\nAA 32 3D\n26 64 31\n55 56 77\n76 56 44\nA9 66 55\n\
84 73 D9\n89 77 99\n31 99 AA\n53 98 3A\nE8 94 54\nB4 CC F1\nFF DD 98\nFF FF FF\n";

        let d = parse_vpl(DUNGEON).unwrap();
        assert_eq!(d[0], [0x24, 0x24, 0x24]);
        assert_eq!(d[1], [0x00, 0x00, 0x00]);
        assert_eq!(d[11], [0x53, 0x87, 0x5C]);
        assert_eq!(d[15], [0xFF, 0xFF, 0xFF]);

        let i = parse_vpl(ISLAND).unwrap();
        assert_eq!(i[0], [0x00, 0x00, 0x00]);
        assert_eq!(i[1], [0x43, 0x33, 0x22]);
        assert_eq!(i[4], [0x26, 0x64, 0x31]);
        assert_eq!(i[15], [0xFF, 0xFF, 0xFF]);
    }

    /// With the default palette the LUT must match the table the stream code
    /// built before custom palettes existed, byte for byte.
    #[test]
    fn default_lut_matches_legacy_table() {
        let mut legacy: Vec<[u8; 8]> = Vec::with_capacity(256);
        for i in 0..256 {
            let c_hi = &C64_PALETTE[(i >> 4) & 0x0F];
            let c_lo = &C64_PALETTE[i & 0x0F];
            legacy.push([
                c_lo[0], c_lo[1], c_lo[2], 255, c_hi[0], c_hi[1], c_hi[2], 255,
            ]);
        }
        assert_eq!(build_packed_lut(&C64_PALETTE), legacy);
    }

    #[test]
    fn packed_lut_low_nibble_is_left_pixel() {
        let lut = build_packed_lut(&C64_PALETTE);
        assert_eq!(lut.len(), 256);
        // 0x21: left = 1 (white), right = 2 (red)
        let e = lut[0x21];
        assert_eq!(&e[0..4], &[0xFF, 0xFF, 0xFF, 255]);
        assert_eq!(&e[4..8], &[0x68, 0x37, 0x2B, 255]);
    }
}
