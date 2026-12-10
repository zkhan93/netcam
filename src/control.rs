//! The tiny control protocol between receivers and the sender.
//!
//! A receiver sends `HEARTBEAT` from its RTP socket to the sender's control
//! port every `INTERVAL`. The sender streams RTP/JPEG back to that address
//! until it hasn't heard from it for `EXPIRY`. UDP only, so it works on any IP
//! link (home Wi-Fi, Ethernet, Wi-Fi Direct) and through NAT.

use std::time::Duration;

pub const HEARTBEAT: &[u8] = b"NETCAM/1 SUBSCRIBE";
pub const DEFAULT_PORT: u16 = 5001;
pub const INTERVAL: Duration = Duration::from_secs(1);
pub const EXPIRY: Duration = Duration::from_secs(4);

pub fn is_heartbeat(b: &[u8]) -> bool {
    b == HEARTBEAT
}
