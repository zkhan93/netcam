//! The slice of the Linux V4L2 ioctl ABI netcam needs (no C headers, no bindgen).
//! Used for both the loopback output (receiver) and USB camera capture (sender).

#![allow(dead_code)]

use std::os::fd::RawFd;

pub const BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
pub const BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
pub const BUF_TYPE_VIDEO_CAPTURE_MPLANE: u32 = 9;
pub const BUF_TYPE_VIDEO_OUTPUT_MPLANE: u32 = 10;
pub const BUF_FLAG_KEYFRAME: u32 = 0x0000_0008;
/// The driver lost part of this frame (e.g. USB packets) but returned it anyway.
pub const BUF_FLAG_ERROR: u32 = 0x0000_0040;
pub const EVENT_SOURCE_CHANGE: u32 = 5;
pub const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
pub const CAP_STREAMING: u32 = 0x0400_0000;
pub const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
pub const FIELD_NONE: u32 = 1;
pub const COLORSPACE_SMPTE170M: u32 = 1;
pub const YCBCR_ENC_601: u32 = 1;
pub const QUANTIZATION_LIM_RANGE: u32 = 2;
pub const MEMORY_MMAP: u32 = 1;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
pub const PIX_FMT_YUYV: u32 = fourcc(b"YUYV");
pub const PIX_FMT_MJPEG: u32 = fourcc(b"MJPG");
pub const PIX_FMT_JPEG: u32 = fourcc(b"JPEG");
pub const PIX_FMT_YUV420: u32 = fourcc(b"YU12");
pub const PIX_FMT_H264: u32 = fourcc(b"H264");

pub fn fourcc_str(f: u32) -> String {
    f.to_le_bytes().iter().map(|&b| b as char).collect()
}

#[repr(C)]
pub struct Capability {
    pub driver: [u8; 16],
    pub card: [u8; 32],
    pub bus_info: [u8; 32],
    pub version: u32,
    pub capabilities: u32,
    pub device_caps: u32,
    pub reserved: [u32; 3],
}

impl Capability {
    /// Capabilities of this device node (not the whole physical device).
    pub fn node_caps(&self) -> u32 {
        if self.capabilities & CAP_DEVICE_CAPS != 0 { self.device_caps } else { self.capabilities }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PixFormat {
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    pub field: u32,
    pub bytesperline: u32,
    pub sizeimage: u32,
    pub colorspace: u32,
    pub priv_: u32,
    pub flags: u32,
    pub ycbcr_enc: u32,
    pub quantization: u32,
    pub xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PlanePixFormat {
    pub sizeimage: u32,
    pub bytesperline: u32,
    pub reserved: [u16; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PixFormatMplane {
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    pub field: u32,
    pub colorspace: u32,
    pub plane_fmt: [PlanePixFormat; 8],
    pub num_planes: u8,
    pub flags: u8,
    pub ycbcr_enc: u8,
    pub quantization: u8,
    pub xfer_func: u8,
    pub reserved: [u8; 7],
}

#[repr(C)]
pub union FormatUnion {
    pub pix: PixFormat,
    pub pix_mp: PixFormatMplane,
    pub raw: [u8; 200],
    _align: [usize; 0], // the kernel union contains pointers
}

#[repr(C)]
pub struct Format {
    pub type_: u32,
    pub fmt: FormatUnion,
}

/// Capture and output parameter blocks share this layout for what we use.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StreamParmInner {
    pub capability: u32,
    pub mode: u32,
    pub numerator: u32,
    pub denominator: u32,
    pub extendedmode: u32,
    pub buffers: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
pub union ParmUnion {
    pub inner: StreamParmInner,
    pub raw: [u8; 200],
}

#[repr(C)]
pub struct StreamParm {
    pub type_: u32,
    pub parm: ParmUnion,
}

#[repr(C)]
pub struct Control {
    pub id: u32,
    pub value: i32,
}

// H.264 encoder controls (V4L2 codec class).
pub const CID_MPEG_VIDEO_BITRATE_MODE: u32 = 0x0099_09ce; // 0 VBR, 1 CBR
pub const CID_MPEG_VIDEO_BITRATE: u32 = 0x0099_09cf;
pub const CID_MPEG_VIDEO_REPEAT_SEQ_HEADER: u32 = 0x0099_09e2;
pub const CID_MPEG_VIDEO_FORCE_KEY_FRAME: u32 = 0x0099_09e5;
pub const CID_MPEG_VIDEO_H264_I_PERIOD: u32 = 0x0099_0a66;
pub const CID_MPEG_VIDEO_H264_LEVEL: u32 = 0x0099_0a67; // menu: 11 = 4.0, 12 = 4.1
pub const CID_MPEG_VIDEO_H264_PROFILE: u32 = 0x0099_0a6b; // menu: 1 = constrained baseline

/// UVC "exposure, auto priority": lets the camera drop its frame rate in dim light.
pub const CID_EXPOSURE_AUTO_PRIORITY: u32 = 0x009a_0903;

/// v4l2loopback's private event: how many readers have the device open
/// (V4L2_EVENT_PRIVATE_START + 0x08E00000 + 1; payload: u32 count).
pub const EVENT_PRI_CLIENT_USAGE: u32 = 0x0800_0000 + 0x08E0_0000 + 1;
pub const EVENT_SUB_FL_SEND_INITIAL: u32 = 1;

#[repr(C)]
pub struct EventSubscription {
    pub type_: u32,
    pub id: u32,
    pub flags: u32,
    pub reserved: [u32; 5],
}

#[repr(C)]
pub struct Event {
    pub type_: u32,
    pub u: EventData,
    pub pending: u32,
    pub sequence: u32,
    pub timestamp: libc::timespec,
    pub id: u32,
    pub reserved: [u32; 8],
}

#[repr(C)]
pub union EventData {
    pub data: [u8; 64],
    _align: [i64; 0], // the kernel union contains __s64 members
}

#[repr(C)]
pub struct RequestBuffers {
    pub count: u32,
    pub type_: u32,
    pub memory: u32,
    pub capabilities: u32,
    pub flags: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timecode {
    pub type_: u32,
    pub flags: u32,
    pub frames: u8,
    pub seconds: u8,
    pub minutes: u8,
    pub hours: u8,
    pub userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union BufferM {
    pub planes: *mut Plane,
    pub offset: u32,
    pub userptr: libc::c_ulong,
    pub fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union PlaneM {
    pub mem_offset: u32,
    pub userptr: libc::c_ulong,
    pub fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Plane {
    pub bytesused: u32,
    pub length: u32,
    pub m: PlaneM,
    pub data_offset: u32,
    pub reserved: [u32; 11],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Buffer {
    pub index: u32,
    pub type_: u32,
    pub bytesused: u32,
    pub flags: u32,
    pub field: u32,
    pub timestamp: libc::timeval,
    pub timecode: Timecode,
    pub sequence: u32,
    pub memory: u32,
    pub m: BufferM,
    pub length: u32,
    pub reserved2: u32,
    pub request_fd: i32,
}

const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as libc::c_ulong
}
const R: u32 = 2;
const W: u32 = 1;
const RW: u32 = 3;
pub const VIDIOC_QUERYCAP: libc::c_ulong = ioc(R, 0, size_of::<Capability>());
pub const VIDIOC_G_FMT: libc::c_ulong = ioc(RW, 4, size_of::<Format>());
pub const VIDIOC_S_FMT: libc::c_ulong = ioc(RW, 5, size_of::<Format>());
pub const VIDIOC_REQBUFS: libc::c_ulong = ioc(RW, 8, size_of::<RequestBuffers>());
pub const VIDIOC_QUERYBUF: libc::c_ulong = ioc(RW, 9, size_of::<Buffer>());
pub const VIDIOC_QBUF: libc::c_ulong = ioc(RW, 15, size_of::<Buffer>());
pub const VIDIOC_DQBUF: libc::c_ulong = ioc(RW, 17, size_of::<Buffer>());
pub const VIDIOC_STREAMON: libc::c_ulong = ioc(W, 18, size_of::<libc::c_int>());
pub const VIDIOC_STREAMOFF: libc::c_ulong = ioc(W, 19, size_of::<libc::c_int>());
pub const VIDIOC_S_PARM: libc::c_ulong = ioc(RW, 22, size_of::<StreamParm>());
pub const VIDIOC_S_CTRL: libc::c_ulong = ioc(RW, 28, size_of::<Control>());
pub const VIDIOC_DQEVENT: libc::c_ulong = ioc(R, 89, size_of::<Event>());
pub const VIDIOC_SUBSCRIBE_EVENT: libc::c_ulong = ioc(W, 90, size_of::<EventSubscription>());

/// `ioctl` that retries on EINTR and turns failure into an io::Error.
pub fn ioctl<T>(fd: RawFd, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
    loop {
        if unsafe { libc::ioctl(fd, req as _, arg as *mut T) } >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

pub fn zeroed<T>() -> T {
    // SAFETY: only used for the plain-old-data V4L2 structs above.
    unsafe { std::mem::zeroed() }
}

pub fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(b)).into_owned()
}

pub fn query_cap(fd: RawFd) -> std::io::Result<Capability> {
    let mut cap: Capability = zeroed();
    ioctl(fd, VIDIOC_QUERYCAP, &mut cap)?;
    Ok(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_the_kernel_abi() {
        assert_eq!(size_of::<Capability>(), 104);
        assert_eq!(size_of::<StreamParm>(), 204);
        assert_eq!(size_of::<RequestBuffers>(), 20);
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600_u32 as libc::c_ulong);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<Format>(), 208);
            assert_eq!(size_of::<Buffer>(), 88);
            assert_eq!(VIDIOC_S_FMT, 0xC0D0_5605_u32 as libc::c_ulong);
            assert_eq!(VIDIOC_DQBUF, 0xC058_5611_u32 as libc::c_ulong);
            assert_eq!(size_of::<Event>(), 136);
            assert_eq!(size_of::<Plane>(), 64);
            assert_eq!(size_of::<PixFormatMplane>(), 192);
            assert_eq!(VIDIOC_DQEVENT, 0x8088_5659_u32 as libc::c_ulong);
            assert_eq!(VIDIOC_SUBSCRIBE_EVENT, 0x4020_565A_u32 as libc::c_ulong);
        }
    }
}
