//! Linux backend: write frames into a v4l2loopback device, which every V4L2
//! app (Chrome/Firefox via PipeWire or directly, Zoom, Cheese, OBS) lists as a webcam.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;

use anyhow::{Context, Result, bail};

use super::CameraOutput;
use crate::frame::Size;

const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_COLORSPACE_SMPTE170M: u32 = 1;
const V4L2_YCBCR_ENC_601: u32 = 1;
const V4L2_QUANTIZATION_LIM_RANGE: u32 = 2;
const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
const V4L2_PIX_FMT_YUYV: u32 = fourcc(b"YUYV");

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union FormatUnion {
    pix: PixFormat,
    raw: [u8; 200],
    _align: [usize; 0], // the kernel union contains pointers
}

#[repr(C)]
struct Format {
    type_: u32,
    fmt: FormatUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OutputParm {
    capability: u32,
    outputmode: u32,
    numerator: u32,
    denominator: u32,
    extendedmode: u32,
    writebuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
union ParmUnion {
    output: OutputParm,
    raw: [u8; 200],
}

#[repr(C)]
struct StreamParm {
    type_: u32,
    parm: ParmUnion,
}

const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as libc::c_ulong
}
const VIDIOC_QUERYCAP: libc::c_ulong = ioc(2, 0, size_of::<Capability>());
const VIDIOC_S_FMT: libc::c_ulong = ioc(3, 5, size_of::<Format>());
const VIDIOC_S_PARM: libc::c_ulong = ioc(3, 22, size_of::<StreamParm>());

fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(b)).into_owned()
}

pub struct Loopback {
    file: File,
    size: Size,
    pub card: String,
}

impl Loopback {
    pub fn open(path: &str, size: Size, fps: u32) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {path} (is v4l2loopback loaded? see README)"))?;
        let fd = file.as_raw_fd();

        let mut cap: Capability = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP as _, &mut cap) } < 0 {
            bail!("{path} is not a V4L2 device: {}", std::io::Error::last_os_error());
        }
        let card = cstr(&cap.card);
        if cap.capabilities & V4L2_CAP_VIDEO_OUTPUT == 0 {
            bail!("{path} ({card}) cannot take output: not a v4l2loopback device?");
        }

        let mut fmt: Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_OUTPUT;
        fmt.fmt.pix = PixFormat {
            width: size.width,
            height: size.height,
            pixelformat: V4L2_PIX_FMT_YUYV,
            field: V4L2_FIELD_NONE,
            bytesperline: size.width * 2,
            sizeimage: size.yuyv_len() as u32,
            colorspace: V4L2_COLORSPACE_SMPTE170M,
            priv_: 0,
            flags: 0,
            ycbcr_enc: V4L2_YCBCR_ENC_601,
            quantization: V4L2_QUANTIZATION_LIM_RANGE,
            xfer_func: 0,
        };
        if unsafe { libc::ioctl(fd, VIDIOC_S_FMT as _, &mut fmt) } < 0 {
            bail!(
                "setting {}x{} YUYV on {path}: {} (another program may be writing to it)",
                size.width,
                size.height,
                std::io::Error::last_os_error()
            );
        }

        // Advertise the frame rate to readers (they see it as the camera's fps).
        let mut parm: StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_OUTPUT;
        parm.parm.output.numerator = 1;
        parm.parm.output.denominator = fps;
        unsafe { libc::ioctl(fd, VIDIOC_S_PARM as _, &mut parm) };

        Ok(Self { file, size, card })
    }
}

impl CameraOutput for Loopback {
    fn size(&self) -> Size {
        self.size
    }

    fn write_frame(&mut self, yuyv: &[u8]) -> Result<()> {
        self.file.write_all(yuyv).context("writing frame to loopback device")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_the_kernel_abi() {
        assert_eq!(size_of::<Capability>(), 104);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<Format>(), 208);
        assert_eq!(size_of::<StreamParm>(), 204);
        assert_eq!(VIDIOC_S_FMT, 0xC0D0_5605_u32 as libc::c_ulong);
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600_u32 as libc::c_ulong);
    }
}
