//! Linux USB camera capture: asks a UVC webcam for MJPEG and hands out the
//! camera's own JPEG frames untouched (no decode, no re-encode).

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use super::{Captured, FrameSource};
use crate::frame::Size;
use crate::v4l2;

const NBUF: u32 = 4;

pub struct V4l2Mjpeg {
    file: File,
    bufs: Vec<(*mut libc::c_void, usize)>,
    pub card: String,
    pub size: Size,
    pub fps: f64,
    streaming: bool,
    stale: u32,
    damaged: u32,
}

// The mmap'd buffers are only touched from the thread that owns the source.
unsafe impl Send for V4l2Mjpeg {}

/// First USB camera's capture node (`/dev/v4l/by-id/*-video-index0`). The Pi's
/// own CSI camera has no by-id entry, so this never picks it.
pub fn find_usb_camera() -> Result<String> {
    let mut found: Vec<String> = std::fs::read_dir("/dev/v4l/by-id")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path().to_string_lossy().into_owned())
                .filter(|p| p.ends_with("-video-index0"))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found.into_iter().next().ok_or_else(|| anyhow::anyhow!("no USB camera found under /dev/v4l/by-id"))
}

impl V4l2Mjpeg {
    /// `steady_fps`: stop the camera from lowering its frame rate in dim light
    /// (UVC exposure auto priority). Apps expect a webcam to keep its rate.
    pub fn open(path: &str, want: Size, fps: u32, steady_fps: bool) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening camera {path}"))?;
        let fd = file.as_raw_fd();
        let cap = v4l2::query_cap(fd).with_context(|| format!("{path} is not a V4L2 device"))?;
        let card = v4l2::cstr(&cap.card);
        let caps = cap.node_caps();
        if caps & v4l2::CAP_VIDEO_CAPTURE == 0 || caps & v4l2::CAP_STREAMING == 0 {
            bail!("{path} ({card}) is not a streaming capture device (try the camera's video-index0 node)");
        }

        let mut fmt: v4l2::Format = v4l2::zeroed();
        fmt.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix.width = want.width;
        fmt.fmt.pix.height = want.height;
        fmt.fmt.pix.pixelformat = v4l2::PIX_FMT_MJPEG;
        fmt.fmt.pix.field = v4l2::FIELD_NONE;
        v4l2::ioctl(fd, v4l2::VIDIOC_S_FMT, &mut fmt).context("setting MJPEG capture format")?;
        let pix = unsafe { fmt.fmt.pix };
        if pix.pixelformat != v4l2::PIX_FMT_MJPEG && pix.pixelformat != v4l2::PIX_FMT_JPEG {
            bail!(
                "{card} does not offer MJPEG (driver chose {}); netcam send needs a camera with native MJPEG",
                v4l2::fourcc_str(pix.pixelformat)
            );
        }
        let size = Size { width: pix.width, height: pix.height };

        let mut parm: v4l2::StreamParm = v4l2::zeroed();
        parm.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE;
        parm.parm.inner.numerator = 1;
        parm.parm.inner.denominator = fps;
        let _ = v4l2::ioctl(fd, v4l2::VIDIOC_S_PARM, &mut parm);
        let got = unsafe { parm.parm.inner };
        let fps = if got.numerator > 0 { got.denominator as f64 / got.numerator as f64 } else { fps as f64 };

        if steady_fps {
            let mut c = v4l2::Control { id: v4l2::CID_EXPOSURE_AUTO_PRIORITY, value: 0 };
            let _ = v4l2::ioctl(fd, v4l2::VIDIOC_S_CTRL, &mut c); // not every camera has it
        }

        let mut req: v4l2::RequestBuffers = v4l2::zeroed();
        req.count = NBUF;
        req.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE;
        req.memory = v4l2::MEMORY_MMAP;
        v4l2::ioctl(fd, v4l2::VIDIOC_REQBUFS, &mut req).context("requesting capture buffers")?;

        let mut me = Self { file, bufs: Vec::new(), card, size, fps, streaming: false, stale: 0, damaged: 0 };
        for i in 0..req.count {
            let mut b = Self::blank_buf();
            b.index = i;
            v4l2::ioctl(fd, v4l2::VIDIOC_QUERYBUF, &mut b).context("querying capture buffer")?;
            let len = b.length as usize;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    b.m.offset as libc::off_t,
                )
            };
            if ptr == libc::MAP_FAILED {
                bail!("mmap of capture buffer failed: {}", std::io::Error::last_os_error());
            }
            me.bufs.push((ptr, len));
            v4l2::ioctl(fd, v4l2::VIDIOC_QBUF, &mut b).context("queueing capture buffer")?;
        }
        let mut t = v4l2::BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
        v4l2::ioctl(fd, v4l2::VIDIOC_STREAMON, &mut t).context("starting capture")?;
        me.streaming = true;
        Ok(me)
    }

    fn blank_buf() -> v4l2::Buffer {
        let mut b: v4l2::Buffer = v4l2::zeroed();
        b.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE;
        b.memory = v4l2::MEMORY_MMAP;
        b
    }
}

impl FrameSource for V4l2Mjpeg {
    fn next_frame(&mut self, out: &mut Vec<u8>) -> Result<Captured> {
        let fd = self.file.as_raw_fd();
        let mut b = Self::blank_buf();
        loop {
            v4l2::ioctl(fd, v4l2::VIDIOC_DQBUF, &mut b).context("reading a frame from the camera")?;
            // Part of the frame was lost on USB. Older kernels dropped these
            // (uvcvideo nodrop=0); since 6.x they arrive flagged, and the gap
            // decodes as a flat gray band across the bottom. Skip them.
            if b.flags & v4l2::BUF_FLAG_ERROR == 0 && b.bytesused > 0 {
                break;
            }
            self.damaged += 1;
            v4l2::ioctl(fd, v4l2::VIDIOC_QBUF, &mut b).context("requeueing capture buffer")?;
            b = Self::blank_buf();
        }
        // If the sender fell behind (slow Wi-Fi, many receivers), newer frames
        // are already waiting: hand those back and use the newest, so delay
        // never piles up. A slow link costs frames, not latency.
        loop {
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut p, 1, 0) } <= 0 || p.revents & libc::POLLIN == 0 {
                break;
            }
            let mut newer = Self::blank_buf();
            if v4l2::ioctl(fd, v4l2::VIDIOC_DQBUF, &mut newer).is_err() {
                break;
            }
            if newer.flags & v4l2::BUF_FLAG_ERROR != 0 || newer.bytesused == 0 {
                self.damaged += 1;
                v4l2::ioctl(fd, v4l2::VIDIOC_QBUF, &mut newer).context("requeueing capture buffer")?;
                continue;
            }
            v4l2::ioctl(fd, v4l2::VIDIOC_QBUF, &mut b).context("requeueing capture buffer")?;
            b = newer;
            self.stale += 1;
        }
        let at = Instant::now();
        let (ptr, len) = self.bufs[b.index as usize];
        let used = (b.bytesused as usize).min(len);
        out.clear();
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr as *const u8, used) });
        v4l2::ioctl(fd, v4l2::VIDIOC_QBUF, &mut b).context("requeueing capture buffer")?;
        // The driver stamps each buffer with its capture time (monotonic
        // clock): how long did this frame wait before we took it?
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        let now_us = now.tv_sec as i64 * 1_000_000 + now.tv_nsec as i64 / 1000;
        let cap_us = b.timestamp.tv_sec as i64 * 1_000_000 + b.timestamp.tv_usec as i64;
        let queued = if cap_us > 0 && now_us >= cap_us && now_us - cap_us < 5_000_000 {
            std::time::Duration::from_micros((now_us - cap_us) as u64)
        } else {
            std::time::Duration::ZERO
        };
        Ok(Captured { at, stale_dropped: std::mem::take(&mut self.stale), damaged_dropped: std::mem::take(&mut self.damaged), queued })
    }
}

impl Drop for V4l2Mjpeg {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        if self.streaming {
            let mut t = v4l2::BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
            let _ = v4l2::ioctl(fd, v4l2::VIDIOC_STREAMOFF, &mut t);
        }
        for &(p, l) in &self.bufs {
            unsafe { libc::munmap(p, l) };
        }
    }
}
