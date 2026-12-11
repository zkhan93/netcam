//! netcam: share a camera over the network and show it as a native webcam.
//!
//! The portable core (network, RTP/JPEG, decode, frames) lives here and is
//! used by the `netcam` command and, through the C API in [`ffi`], by the
//! macOS Camera Extension.

pub mod audio;
pub mod audio_rx;
pub mod camera;
pub mod capture;
pub mod control;
pub mod encode;
pub mod ffi;
pub mod frame;
pub mod h264;
pub mod jpeg_tables;
#[cfg(target_os = "linux")]
pub mod m2m;
#[cfg(target_os = "linux")]
pub mod mic;
pub mod net;
pub mod recv;
pub mod rtp;
pub mod rtpjpeg;
pub mod rtpjpeg_pay;
pub mod send;
pub mod stamp;
#[cfg(target_os = "linux")]
pub mod v4l2;
