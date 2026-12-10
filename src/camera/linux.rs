//! Linux backend: write frames into a v4l2loopback device, which every V4L2
//! app (Chrome/Firefox via PipeWire or directly, Zoom, Cheese, OBS) lists as a webcam.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;

use anyhow::{Context, Result, bail};

use super::CameraOutput;
use crate::frame::Size;
use crate::v4l2;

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

        let cap = v4l2::query_cap(fd).with_context(|| format!("{path} is not a V4L2 device"))?;
        let card = v4l2::cstr(&cap.card);
        if cap.capabilities & v4l2::CAP_VIDEO_OUTPUT == 0 {
            bail!("{path} ({card}) cannot take output: not a v4l2loopback device?");
        }

        let mut fmt: v4l2::Format = v4l2::zeroed();
        fmt.type_ = v4l2::BUF_TYPE_VIDEO_OUTPUT;
        fmt.fmt.pix = v4l2::PixFormat {
            width: size.width,
            height: size.height,
            pixelformat: v4l2::PIX_FMT_YUYV,
            field: v4l2::FIELD_NONE,
            bytesperline: size.width * 2,
            sizeimage: size.yuyv_len() as u32,
            colorspace: v4l2::COLORSPACE_SMPTE170M,
            priv_: 0,
            flags: 0,
            ycbcr_enc: v4l2::YCBCR_ENC_601,
            quantization: v4l2::QUANTIZATION_LIM_RANGE,
            xfer_func: 0,
        };
        v4l2::ioctl(fd, v4l2::VIDIOC_S_FMT, &mut fmt).with_context(|| {
            format!(
                "setting {}x{} YUYV on {path} (another program may be writing to it)",
                size.width, size.height
            )
        })?;

        // Advertise the frame rate to readers (they see it as the camera's fps).
        let mut parm: v4l2::StreamParm = v4l2::zeroed();
        parm.type_ = v4l2::BUF_TYPE_VIDEO_OUTPUT;
        parm.parm.inner.numerator = 1;
        parm.parm.inner.denominator = fps;
        let _ = v4l2::ioctl(fd, v4l2::VIDIOC_S_PARM, &mut parm);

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
