//! Per-packet Wi-Fi/QoS priority. Audio is marked DSCP EF (voice) and video
//! AF41 (interactive video). Linux maps these to the WMM voice and video
//! access categories on the sender's radio, and most access points honour
//! them on the downlink, so a Teams call's audio isn't queued behind 50+
//! Mbit/s of MJPEG on the same Wi-Fi.

use std::io;
use std::net::{SocketAddr, UdpSocket};

/// DSCP EF (46) in the TOS byte: voice.
pub const TOS_VOICE: u8 = 46 << 2;
/// DSCP AF41 (34) in the TOS byte: interactive video.
pub const TOS_VIDEO: u8 = 34 << 2;

/// `send_to` with the IPv4 TOS byte set for this packet only (IP_TOS as
/// ancillary data), so one socket can carry differently marked streams.
#[cfg(target_os = "linux")]
pub fn send_with_tos(sock: &UdpSocket, buf: &[u8], to: SocketAddr, tos: u8) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let SocketAddr::V4(v4) = to else { return sock.send_to(buf, to) };
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = v4.port().to_be();
    addr.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
    let mut iov = libc::iovec { iov_base: buf.as_ptr() as *mut _, iov_len: buf.len() };
    let tos_val: libc::c_int = tos as libc::c_int;
    let space = unsafe { libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) } as usize;
    let mut cbuf = [0u8; 64];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_name = &mut addr as *mut _ as *mut _;
    msg.msg_namelen = size_of::<libc::sockaddr_in>() as u32;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr() as *mut _;
    msg.msg_controllen = space as _;
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::IPPROTO_IP;
        (*c).cmsg_type = libc::IP_TOS;
        (*c).cmsg_len = libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as _;
        std::ptr::copy_nonoverlapping(&tos_val as *const _ as *const u8, libc::CMSG_DATA(c), size_of::<libc::c_int>());
    }
    let n = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

#[cfg(not(target_os = "linux"))]
pub fn send_with_tos(sock: &UdpSocket, buf: &[u8], to: SocketAddr, _tos: u8) -> io::Result<usize> {
    sock.send_to(buf, to)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn marked_packets_arrive_with_their_tos() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        // ask the kernel to report the TOS of received packets
        let on: libc::c_int = 1;
        unsafe {
            use std::os::fd::AsRawFd;
            libc::setsockopt(rx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_RECVTOS, &on as *const _ as *const _, 4);
        }
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        send_with_tos(&tx, b"voice", rx.local_addr().unwrap(), TOS_VOICE).unwrap();
        // read with recvmsg to see the TOS
        use std::os::fd::AsRawFd;
        let mut data = [0u8; 16];
        let mut iov = libc::iovec { iov_base: data.as_mut_ptr() as *mut _, iov_len: 16 };
        let mut cbuf = [0u8; 64];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut _;
        msg.msg_controllen = 64;
        let n = unsafe { libc::recvmsg(rx.as_raw_fd(), &mut msg, 0) };
        assert_eq!(n, 5);
        let c = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        assert!(!c.is_null());
        let tos = unsafe { *libc::CMSG_DATA(c) };
        assert_eq!(tos, TOS_VOICE);
    }
}
