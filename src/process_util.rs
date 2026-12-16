//! Spawning helper for background command-line tools.
//!
//! The release build is a GUI-subsystem app on Windows, so it has no console.
//! When it starts a console program (`arp.exe`, `git.exe`, …) Windows creates
//! a fresh console window for the child, which pops up and vanishes again.
//! Done from the periodic status poll this showed up as a window flashing
//! every poll (issue #187). `CREATE_NO_WINDOW` suppresses that console.

use std::ffi::OsStr;
use std::process::Command;

/// A [`Command`] for a console tool that must never show a window.
pub fn background_command<S: AsRef<OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// <https://learn.microsoft.com/windows/win32/procthread/process-creation-flags>
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
