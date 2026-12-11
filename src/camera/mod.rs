//! The per-OS "virtual webcam" half. Everything else in netcam is portable.
//!
//! - Linux: v4l2loopback (`linux.rs`).
//! - macOS: a CoreMediaIO Camera Extension (planned; see README).
//! - Windows: MFCreateVirtualCamera (planned; see README).

use anyhow::Result;

use crate::frame::Size;

#[cfg(target_os = "linux")]
pub mod linux;

pub trait CameraOutput {
    /// The fixed size every frame must have (YUYV, `size.yuyv_len()` bytes).
    fn size(&self) -> Size;
    fn write_frame(&mut self, yuyv: &[u8]) -> Result<()>;
    /// Whether any app is using the camera right now. The receiver only asks
    /// the sender for video while this is true. Default: always.
    fn in_use(&mut self) -> bool {
        true
    }
}

/// Discards frames; for running the receiver without a camera device.
pub struct NullOutput(pub Size);

impl CameraOutput for NullOutput {
    fn size(&self) -> Size {
        self.0
    }
    fn write_frame(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
}
