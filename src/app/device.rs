//! DEVICE tab handlers — drive control, keyboard injection, debug register,
//! and the debug bus-trace stream capture. Extracted from `main.rs::update`.

use iced::Task;

use crate::api;
use crate::debug_stream;
use crate::{Message, Ultimate64Browser, UserMessage};

impl Ultimate64Browser {
    /// Re-poll device status shortly after a drive change so the drive-control
    /// strip reflects the new type/power. `RefreshStatus` is a no-op when
    /// disconnected, so this only does work while connected.
    fn refresh_drives_soon() -> Task<Message> {
        Task::perform(
            async {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            },
            |_| Message::RefreshStatus,
        )
    }

    pub(crate) fn handle_device_set_drive_mode(
        &mut self,
        drive: String,
        mode: String,
    ) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::batch([
            Task::perform(
                async move {
                    api::set_drive_mode_async(&host, &drive, &mode, password.as_deref()).await
                },
                Message::MachineCommandCompleted,
            ),
            Self::refresh_drives_soon(),
        ])
    }

    pub(crate) fn handle_device_drive_power(&mut self, drive: String, on: bool) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::batch([
            Task::perform(
                async move { api::drive_power_async(&host, &drive, on, password.as_deref()).await },
                Message::MachineCommandCompleted,
            ),
            Self::refresh_drives_soon(),
        ])
    }

    pub(crate) fn handle_device_drive_reset(&mut self, drive: String) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::batch([
            Task::perform(
                async move { api::drive_reset_async(&host, &drive, password.as_deref()).await },
                Message::MachineCommandCompleted,
            ),
            Self::refresh_drives_soon(),
        ])
    }

    pub(crate) fn handle_device_send_keys(&mut self) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        if self.device_keyboard_input.is_empty() {
            return Task::none();
        }
        let password = self.settings.connection.password.clone();
        // Append RETURN so a typed command actually executes. This writes
        // PETSCII into the KERNAL keyboard buffer ($0277) — only code that
        // reads via the KERNAL (BASIC prompt, GETIN) sees it; programs
        // scanning the CIA keyboard matrix directly do not.
        let text = format!("{}\n", self.device_keyboard_input);
        Task::perform(
            async move {
                api::type_text_async(&host, &text, password.as_deref())
                    .await
                    .map(|_| "Sent keystrokes".to_string())
            },
            Message::MachineCommandCompleted,
        )
    }

    pub(crate) fn handle_device_read_debugreg(&mut self) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::perform(
            async move { api::read_debugreg_async(&host, password.as_deref()).await },
            Message::DeviceDebugRegRead,
        )
    }

    pub(crate) fn handle_device_debugreg_read(
        &mut self,
        result: Result<u8, String>,
    ) -> Task<Message> {
        match result {
            Ok(v) => {
                self.device_debugreg_value = Some(v);
                self.user_message = Some(UserMessage::Info(format!("Debug register = ${:02X}", v)));
            }
            Err(e) => {
                self.user_message = Some(UserMessage::Error(e));
            }
        }
        Task::none()
    }

    pub(crate) fn handle_device_write_debugreg(&mut self) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        // Accept hex with optional 0x/$ prefix.
        let raw = self.device_debugreg_input.trim();
        let raw = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix('$'))
            .unwrap_or(raw);
        let Ok(value) = u8::from_str_radix(raw, 16) else {
            self.user_message = Some(UserMessage::Error(
                "Debug register: enter a hex byte (00–FF)".to_string(),
            ));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::perform(
            async move { api::write_debugreg_async(&host, value, password.as_deref()).await },
            Message::MachineCommandCompleted,
        )
    }

    pub(crate) fn handle_device_debug_stream_start(&mut self) -> Task<Message> {
        self.debug_stream.set_host(
            self.host_url.clone(),
            self.settings.connection.password.clone(),
            self.settings.connection.stream_control_method,
        );
        match self.debug_stream.start() {
            Ok(()) => {
                self.user_message = Some(UserMessage::Info(
                    "Debug stream capture started".to_string(),
                ));
            }
            Err(e) => {
                self.user_message = Some(UserMessage::Error(format!("Debug stream: {}", e)));
            }
        }
        Task::none()
    }

    pub(crate) fn handle_device_debug_stream_stop(&mut self) -> Task<Message> {
        self.debug_stream.stop();
        self.user_message = Some(UserMessage::Info(format!(
            "Debug stream stopped — {} packets captured",
            self.debug_stream.packets()
        )));
        Task::none()
    }

    pub(crate) fn handle_device_debug_stream_save(&mut self) -> Task<Message> {
        let data = self.debug_stream.snapshot();
        Task::perform(
            debug_stream::save_capture_async(data),
            Message::DeviceDebugStreamSaved,
        )
    }

    pub(crate) fn handle_device_debug_stream_saved(
        &mut self,
        result: Result<String, String>,
    ) -> Task<Message> {
        match result {
            Ok(path) => {
                self.user_message = Some(UserMessage::Info(format!("Capture saved: {}", path)));
            }
            Err(e) => {
                self.user_message = Some(UserMessage::Error(e));
            }
        }
        Task::none()
    }

    // ── Drive ROM loading ────────────────────────────────────────────

    pub(crate) fn handle_device_load_drive_rom(&mut self, drive: String) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let path = self.device_drive_rom_path.trim().to_string();
        if path.is_empty() {
            self.user_message = Some(UserMessage::Error(
                "Drive ROM: enter a path on the device, or use Upload ROM… to send one from here"
                    .to_string(),
            ));
            return Task::none();
        }
        let password = self.settings.connection.password.clone();
        Task::batch([
            Task::perform(
                async move {
                    api::load_drive_rom_async(&host, &drive, &path, password.as_deref()).await
                },
                Message::MachineCommandCompleted,
            ),
            // Loading a ROM resets the drive, so the status strip is stale.
            Self::refresh_drives_soon(),
        ])
    }

    pub(crate) fn handle_device_pick_drive_rom(&mut self, drive: String) -> Task<Message> {
        if self.host_url.is_none() {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        }
        Task::perform(api::pick_drive_rom_async(), move |result| {
            Message::DeviceDriveRomPicked(drive.clone(), result)
        })
    }

    pub(crate) fn handle_device_drive_rom_picked(
        &mut self,
        drive: String,
        result: Result<(String, Vec<u8>), String>,
    ) -> Task<Message> {
        let (name, data) = match result {
            Ok(picked) => picked,
            // "Cancelled" is the user closing the dialog, not a fault.
            Err(e) if e == "Cancelled" => return Task::none(),
            Err(e) => {
                self.user_message = Some(UserMessage::Error(format!("Drive ROM: {}", e)));
                return Task::none();
            }
        };
        // Check the size here as well as in the upload call: it saves pushing a
        // file that cannot work over the wire, and names the file that is wrong.
        if !api::is_valid_drive_rom_size(data.len()) {
            self.user_message = Some(UserMessage::Error(format!(
                "Drive ROM: {} is {} bytes — a drive ROM must be exactly 16 KB or 32 KB",
                name,
                data.len()
            )));
            return Task::none();
        }
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        let password = self.settings.connection.password.clone();
        Task::batch([
            Task::perform(
                async move {
                    api::upload_drive_rom_async(&host, &drive, &name, data, password.as_deref())
                        .await
                },
                Message::MachineCommandCompleted,
            ),
            Self::refresh_drives_soon(),
        ])
    }

    // ── Cartridge bus timing capture ─────────────────────────────────

    pub(crate) fn handle_device_measure_bus(&mut self) -> Task<Message> {
        let Some(host) = self.host_url.clone() else {
            self.user_message = Some(UserMessage::Error("Not connected".to_string()));
            return Task::none();
        };
        if self.device_bus_measure_busy {
            return Task::none();
        }
        self.device_bus_measure_busy = true;
        self.user_message = Some(UserMessage::Info("Capturing bus timing…".to_string()));
        let password = self.settings.connection.password.clone();
        Task::perform(
            async move { api::measure_bus_timing_async(&host, password.as_deref()).await },
            Message::DeviceMeasureBusDone,
        )
    }

    pub(crate) fn handle_device_measure_bus_done(
        &mut self,
        result: Result<api::BusMeasurement, String>,
    ) -> Task<Message> {
        self.device_bus_measure_busy = false;
        match result {
            Ok(api::BusMeasurement::Vcd(data)) => {
                self.user_message = Some(UserMessage::Info(format!(
                    "Captured {:.1} KiB of bus timing",
                    data.len() as f64 / 1024.0
                )));
                Task::perform(
                    api::save_bus_measurement_async(data),
                    Message::DeviceMeasureBusSaved,
                )
            }
            // Not a failure: the measurement block is an optional part of the
            // FPGA build and is absent on most cartridges.
            Ok(api::BusMeasurement::Unsupported) => {
                self.user_message = Some(UserMessage::Info(
                    "This device's FPGA build has no bus-measurement block —                      usually the case on the cartridges"
                        .to_string(),
                ));
                Task::none()
            }
            Err(e) => {
                self.user_message = Some(UserMessage::Error(e));
                Task::none()
            }
        }
    }

    pub(crate) fn handle_device_measure_bus_saved(
        &mut self,
        result: Result<String, String>,
    ) -> Task<Message> {
        match result {
            Ok(path) => {
                self.user_message = Some(UserMessage::Info(format!("Capture saved: {}", path)));
            }
            // The save dialog being dismissed is not worth an error banner; the
            // capture count has already been reported.
            Err(e) if e == "Save cancelled" => {}
            Err(e) => {
                self.user_message = Some(UserMessage::Error(e));
            }
        }
        Task::none()
    }
}
