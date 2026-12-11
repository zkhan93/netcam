//! Hardware H.264 on the Raspberry Pi 4: the camera's MJPEG goes through the
//! VideoCore hardware MJPEG decoder (/dev/video10) into the hardware H.264
//! encoder (/dev/video11), with near-zero CPU. Both are V4L2 memory-to-memory
//! (multi-planar) devices: you queue input buffers on the OUTPUT side and
//! collect results from the CAPTURE side.
//!
//! The stream is low-latency: Constrained Baseline, no B-frames, constant
//! bitrate, SPS/PPS repeated with every keyframe, keyframes on request.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::v4l2;

struct Mapped {
    ptr: *mut libc::c_void,
    len: usize,
}

/// One V4L2 mem-to-mem device with mmap'd single-plane buffers on both sides.
struct M2m {
    file: File,
    name: &'static str,
    out: Vec<Mapped>,
    out_free: Vec<u32>,
    cap: Vec<Mapped>,
    streaming: bool,
}

unsafe impl Send for M2m {}

pub struct PlaneFmt {
    pub width: u32,
    pub height: u32,
    pub bytesperline: u32,
    pub sizeimage: u32,
}

impl M2m {
    fn open(path: &str, name: &'static str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("opening {name} ({path})"))?;
        Ok(Self { file, name, out: Vec::new(), out_free: Vec::new(), cap: Vec::new(), streaming: false })
    }

    fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    fn set_fmt(&self, type_: u32, w: u32, h: u32, fourcc: u32, sizeimage: u32, bpl: u32) -> Result<PlaneFmt> {
        let mut f: v4l2::Format = v4l2::zeroed();
        f.type_ = type_;
        unsafe {
            f.fmt.pix_mp.width = w;
            f.fmt.pix_mp.height = h;
            f.fmt.pix_mp.pixelformat = fourcc;
            f.fmt.pix_mp.field = v4l2::FIELD_NONE;
            f.fmt.pix_mp.num_planes = 1;
            f.fmt.pix_mp.plane_fmt[0].sizeimage = sizeimage;
            f.fmt.pix_mp.plane_fmt[0].bytesperline = bpl;
        }
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_S_FMT, &mut f)
            .with_context(|| format!("{}: setting {} format", self.name, v4l2::fourcc_str(fourcc)))?;
        let p = unsafe { f.fmt.pix_mp };
        if p.pixelformat != fourcc {
            bail!("{}: wanted {}, driver chose {}", self.name, v4l2::fourcc_str(fourcc), v4l2::fourcc_str(p.pixelformat));
        }
        Ok(PlaneFmt {
            width: p.width,
            height: p.height,
            bytesperline: p.plane_fmt[0].bytesperline,
            sizeimage: p.plane_fmt[0].sizeimage,
        })
    }

    fn set_ctrl(&self, id: u32, value: i32) -> Result<()> {
        let mut c = v4l2::Control { id, value };
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_S_CTRL, &mut c)
            .with_context(|| format!("{}: setting control {id:#x} = {value}", self.name))
    }

    fn buf(type_: u32, index: u32, planes: &mut [v4l2::Plane; 1]) -> v4l2::Buffer {
        let mut b: v4l2::Buffer = v4l2::zeroed();
        b.type_ = type_;
        b.memory = v4l2::MEMORY_MMAP;
        b.index = index;
        b.length = 1;
        b.m.planes = planes.as_mut_ptr();
        b
    }

    fn alloc(&mut self, type_: u32, count: u32) -> Result<Vec<Mapped>> {
        let mut req: v4l2::RequestBuffers = v4l2::zeroed();
        req.count = count;
        req.type_ = type_;
        req.memory = v4l2::MEMORY_MMAP;
        let side = if type_ == v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE { "input" } else { "output" };
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_REQBUFS, &mut req)
            .with_context(|| format!("{}: allocating {count} {side} buffers", self.name))?;
        let mut maps = Vec::new();
        for i in 0..req.count {
            let mut planes: [v4l2::Plane; 1] = [v4l2::zeroed()];
            let mut b = Self::buf(type_, i, &mut planes);
            v4l2::ioctl(self.fd(), v4l2::VIDIOC_QUERYBUF, &mut b).with_context(|| format!("{}: QUERYBUF", self.name))?;
            let len = planes[0].length as usize;
            let off = unsafe { planes[0].m.mem_offset } as libc::off_t;
            let ptr = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, self.fd(), off)
            };
            if ptr == libc::MAP_FAILED {
                bail!("{}: mmap failed: {}", self.name, std::io::Error::last_os_error());
            }
            maps.push(Mapped { ptr, len });
        }
        Ok(maps)
    }

    /// Encoder order: allocate both sides, then stream both.
    fn setup_buffers(&mut self, out_count: u32, cap_count: u32) -> Result<()> {
        self.out = self.alloc(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, out_count)?;
        self.out_free = (0..self.out.len() as u32).collect();
        self.cap = self.alloc(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, cap_count)?;
        for i in 0..self.cap.len() as u32 {
            self.requeue_cap(i)?;
        }
        self.stream(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, true)?;
        self.stream(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, true)?;
        self.streaming = true;
        Ok(())
    }

    /// Decoder order: only the input side now; the capture side is built
    /// after the decoder reports the stream's format (SOURCE_CHANGE).
    fn setup_input_only(&mut self, out_count: u32) -> Result<()> {
        self.out = self.alloc(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, out_count)?;
        self.out_free = (0..self.out.len() as u32).collect();
        self.stream(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, true)?;
        self.streaming = true;
        Ok(())
    }

    fn stream(&self, type_: u32, on: bool) -> Result<()> {
        let mut t = type_ as libc::c_int;
        let req = if on { v4l2::VIDIOC_STREAMON } else { v4l2::VIDIOC_STREAMOFF };
        v4l2::ioctl(self.fd(), req, &mut t).with_context(|| format!("{}: STREAM{}", self.name, if on { "ON" } else { "OFF" }))
    }

    fn setup_capture(&mut self, count: u32) -> Result<()> {
        self.cap = self.alloc(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, count)?;
        for i in 0..self.cap.len() as u32 {
            self.requeue_cap(i)?;
        }
        self.stream(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, true)
    }

    /// Stateful-decoder handshake: after the first input the decoder reports
    /// SOURCE_CHANGE and waits until the capture side is rebuilt to the format
    /// it detected. Returns the new capture format if that happened.
    fn handle_source_change(&mut self) -> Result<Option<PlaneFmt>> {
        let mut changed = false;
        loop {
            if self.poll(libc::POLLPRI, 0) & libc::POLLPRI == 0 {
                break;
            }
            let mut ev: v4l2::Event = v4l2::zeroed();
            if v4l2::ioctl(self.fd(), v4l2::VIDIOC_DQEVENT, &mut ev).is_err() {
                break;
            }
            changed |= ev.type_ == v4l2::EVENT_SOURCE_CHANGE;
        }
        if !changed {
            return Ok(None);
        }
        if !self.cap.is_empty() {
            self.stream(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, false)?;
        }
        for m in self.cap.drain(..) {
            unsafe { libc::munmap(m.ptr, m.len) };
        }
        let mut req: v4l2::RequestBuffers = v4l2::zeroed();
        req.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        req.memory = v4l2::MEMORY_MMAP;
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_REQBUFS, &mut req).with_context(|| format!("{}: freeing capture", self.name))?;
        let mut f: v4l2::Format = v4l2::zeroed();
        f.type_ = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_G_FMT, &mut f).with_context(|| format!("{}: G_FMT", self.name))?;
        let p = unsafe { f.fmt.pix_mp };
        self.setup_capture(4)?;
        Ok(Some(PlaneFmt {
            width: p.width,
            height: p.height,
            bytesperline: p.plane_fmt[0].bytesperline,
            sizeimage: p.plane_fmt[0].sizeimage,
        }))
    }

    fn subscribe_source_change(&self) -> Result<()> {
        let mut sub: v4l2::EventSubscription = v4l2::zeroed();
        sub.type_ = v4l2::EVENT_SOURCE_CHANGE;
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_SUBSCRIBE_EVENT, &mut sub)
            .with_context(|| format!("{}: subscribing to source changes", self.name))
    }

    fn requeue_cap(&mut self, index: u32) -> Result<()> {
        let mut planes: [v4l2::Plane; 1] = [v4l2::zeroed()];
        planes[0].length = self.cap[index as usize].len as u32;
        let mut b = Self::buf(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, index, &mut planes);
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_QBUF, &mut b).with_context(|| format!("{}: QBUF capture", self.name))
    }

    /// Take back OUTPUT buffers the device has finished with (non-blocking).
    fn reclaim_out(&mut self) {
        loop {
            let mut planes: [v4l2::Plane; 1] = [v4l2::zeroed()];
            let mut b = Self::buf(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, 0, &mut planes);
            if v4l2::ioctl(self.fd(), v4l2::VIDIOC_DQBUF, &mut b).is_err() {
                return;
            }
            self.out_free.push(b.index);
        }
    }

    /// Queue input bytes; waits briefly for a free buffer if all are busy.
    fn queue_out(&mut self, data: &[u8], wait: Duration) -> Result<()> {
        let deadline = Instant::now() + wait;
        loop {
            self.reclaim_out();
            if !self.out_free.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                bail!("{}: no free input buffer", self.name);
            }
            self.poll(libc::POLLOUT, 5);
        }
        let idx = self.out_free.pop().unwrap();
        let m = &self.out[idx as usize];
        if data.len() > m.len {
            self.out_free.push(idx);
            bail!("{}: input of {} bytes exceeds buffer of {}", self.name, data.len(), m.len);
        }
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), m.ptr as *mut u8, data.len()) };
        let mut planes: [v4l2::Plane; 1] = [v4l2::zeroed()];
        planes[0].bytesused = data.len() as u32;
        planes[0].length = m.len as u32;
        let mut b = Self::buf(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, idx, &mut planes);
        v4l2::ioctl(self.fd(), v4l2::VIDIOC_QBUF, &mut b).with_context(|| format!("{}: QBUF output", self.name))
    }

    fn poll(&self, events: i16, timeout_ms: i32) -> i16 {
        let mut p = libc::pollfd { fd: self.fd(), events, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, timeout_ms) } > 0 { p.revents } else { 0 }
    }

    /// Next finished CAPTURE buffer: (index, bytes used, flags), waiting up to `timeout`.
    fn dq_cap(&mut self, timeout: Duration) -> Option<(u32, usize, u32)> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut planes: [v4l2::Plane; 1] = [v4l2::zeroed()];
            let mut b = Self::buf(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, 0, &mut planes);
            if v4l2::ioctl(self.fd(), v4l2::VIDIOC_DQBUF, &mut b).is_ok() {
                return Some((b.index, planes[0].bytesused as usize, b.flags));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            self.poll(libc::POLLIN, left.as_millis().max(1) as i32);
        }
    }

    fn cap_data(&self, index: u32, len: usize) -> &[u8] {
        let m = &self.cap[index as usize];
        unsafe { std::slice::from_raw_parts(m.ptr as *const u8, len.min(m.len)) }
    }
}

impl Drop for M2m {
    fn drop(&mut self) {
        if self.streaming {
            for t in [v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE] {
                let mut t = t as libc::c_int;
                let _ = v4l2::ioctl(self.fd(), v4l2::VIDIOC_STREAMOFF, &mut t);
            }
        }
        for m in self.out.iter().chain(self.cap.iter()) {
            unsafe { libc::munmap(m.ptr, m.len) };
        }
    }
}

pub struct EncodedFrame {
    /// H.264 Annex-B access unit (start codes included).
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// MJPEG → (hardware or software decode) → raw → (hardware encode) → H.264.
pub struct HwH264 {
    /// None: decode JPEG in software and feed RGB to the encoder.
    dec: Option<M2m>,
    enc: M2m,
    yuv_len: usize,
    pub width: u32,
    pub height: u32,
    bitrate: u32,
    pool: Option<DecodePool>,
}

/// Software JPEG decode on several cores: frames are decoded in parallel and
/// handed to the encoder in order. One frame takes as long as ever to decode
/// (latency), but N threads decode N frames at once (throughput).
struct DecodePool {
    jobs: Option<std::sync::mpsc::Sender<(u64, Vec<u8>)>>,
    done: std::sync::mpsc::Receiver<(u64, Result<Vec<u8>>)>,
    workers: Vec<std::thread::JoinHandle<()>>,
    next_in: u64,
    next_out: u64,
    ready: std::collections::BTreeMap<u64, Result<Vec<u8>>>,
    threads: usize,
}

impl DecodePool {
    fn new(threads: usize, width: u32, height: u32) -> Self {
        let (jtx, jrx) = std::sync::mpsc::channel::<(u64, Vec<u8>)>();
        let (dtx, drx) = std::sync::mpsc::channel();
        let jrx = std::sync::Arc::new(std::sync::Mutex::new(jrx));
        let workers = (0..threads)
            .map(|i| {
                let (jrx, dtx) = (jrx.clone(), dtx.clone());
                std::thread::Builder::new()
                    .name(format!("jpeg-decode-{i}"))
                    .spawn(move || {
                        let mut rgb = Vec::new();
                        loop {
                            let Ok((seq, jpeg)) = jrx.lock().unwrap().recv() else { return };
                            let r = crate::encode::jpeg_to_rgb(&jpeg, &mut rgb).and_then(|(w, h)| {
                                if (w as u32, h as u32) != (width, height) {
                                    bail!("camera sent {w}x{h}, encoder set up for {width}x{height}");
                                }
                                Ok(rgb.clone())
                            });
                            if dtx.send((seq, r)).is_err() {
                                return;
                            }
                        }
                    })
                    .expect("spawning decode thread")
            })
            .collect();
        Self { jobs: Some(jtx), done: drx, workers, next_in: 0, next_out: 0, ready: Default::default(), threads }
    }

    /// Submit a frame; returns decoded frames that are ready, in order. Blocks
    /// only while all threads are busy, so the camera's newest-frame logic
    /// (not this queue) decides which frames get skipped.
    fn push(&mut self, jpeg: &[u8]) -> Vec<Result<Vec<u8>>> {
        while self.next_in - self.next_out >= self.threads as u64 {
            match self.done.recv() {
                Ok((seq, r)) => {
                    self.ready.insert(seq, r);
                }
                Err(_) => break,
            }
            if self.ready.contains_key(&self.next_out) {
                break;
            }
        }
        if let Some(j) = &self.jobs {
            let _ = j.send((self.next_in, jpeg.to_vec()));
            self.next_in += 1;
        }
        while let Ok((seq, r)) = self.done.try_recv() {
            self.ready.insert(seq, r);
        }
        let mut out = Vec::new();
        while let Some(r) = self.ready.remove(&self.next_out) {
            out.push(r);
            self.next_out += 1;
        }
        out
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        self.jobs.take();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

impl HwH264 {
    /// Software JPEG decode (CPU) + hardware H.264 encode: the encoder is the
    /// proven block (rpicam-vid uses it); the hardware MJPEG decoder isn't
    /// used at all, so it can't wedge the firmware.
    pub fn new_sw_decode(width: u32, height: u32, fps: u32, bitrate: u32, threads: usize) -> Result<Self> {
        let mut enc = M2m::open("/dev/video11", "hardware H.264 encoder")?;
        let rgb3 = v4l2::fourcc(b"RGB3");
        enc.set_fmt(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, width, height, rgb3, width * height * 3, width * 3)?;
        enc.set_fmt(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, width, height, v4l2::PIX_FMT_H264, 2 << 20, 0)?;
        Self::configure_encoder(&enc, fps, bitrate)?;
        enc.setup_buffers(4, 4)?;
        let pool = Some(DecodePool::new(threads.max(1), width, height));
        Ok(Self { dec: None, enc, yuv_len: 0, width, height, bitrate, pool })
    }

    fn configure_encoder(enc: &M2m, fps: u32, bitrate: u32) -> Result<()> {
        let mut parm: v4l2::StreamParm = v4l2::zeroed();
        parm.type_ = v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        parm.parm.inner.numerator = 1;
        parm.parm.inner.denominator = fps;
        let _ = v4l2::ioctl(enc.fd(), v4l2::VIDIOC_S_PARM, &mut parm);
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_H264_PROFILE, 1)?; // constrained baseline
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_H264_LEVEL, 12)?; // 4.1: 1080p30
        // Variable bitrate around the target. CBR on this encoder makes it
        // ~5x slower (6.9 vs 36 fps at 1080p, measured) or fails to start.
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_BITRATE_MODE, 0)?;
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_BITRATE, bitrate as i32)?;
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_REPEAT_SEQ_HEADER, 1)?; // SPS/PPS with each keyframe
        enc.set_ctrl(v4l2::CID_MPEG_VIDEO_H264_I_PERIOD, (fps * 2) as i32)?; // a keyframe every 2 s
        Ok(())
    }

    /// Hardware JPEG decode + hardware encode (experimental: the decoder
    /// stalled and wedged the firmware in tests; see README).
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self> {
        let mut dec = M2m::open("/dev/video10", "hardware MJPEG decoder")?;
        let mut enc = M2m::open("/dev/video11", "hardware H.264 encoder")?;

        dec.set_fmt(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, width, height, v4l2::PIX_FMT_MJPEG, 2 << 20, 0)?;
        let raw = dec.set_fmt(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, width, height, v4l2::PIX_FMT_YUV420, 0, 0)?;
        // The encoder reads exactly the decoder's layout (stride and plane
        // sizes), so frames pass straight through with one copy.
        let src = enc.set_fmt(
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            raw.width,
            raw.height,
            v4l2::PIX_FMT_YUV420,
            raw.sizeimage,
            raw.bytesperline,
        )?;
        if src.bytesperline != raw.bytesperline || src.sizeimage < raw.sizeimage {
            bail!(
                "decoder and encoder disagree on the frame layout (stride {} vs {}, size {} vs {})",
                raw.bytesperline,
                src.bytesperline,
                raw.sizeimage,
                src.sizeimage
            );
        }
        enc.set_fmt(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, width, height, v4l2::PIX_FMT_H264, 2 << 20, 0)?;

        Self::configure_encoder(&enc, fps, bitrate)?;
        dec.subscribe_source_change()?;
        dec.setup_input_only(2)?;
        enc.setup_buffers(2, 4)?;
        Ok(Self {
            dec: Some(dec),
            enc,
            yuv_len: raw.sizeimage as usize,
            width: raw.width,
            height: raw.height,
            bitrate,
            pool: None,
        })
    }

    /// Encoder-only benchmark: open the hardware encoder for raw frames of
    /// `fourcc` (RGB3 or YU12), feed `frame` as fast as it accepts it, and
    /// report frames per second.
    pub fn bench_encoder(width: u32, height: u32, fourcc: u32, frame: &[u8], seconds: u64) -> Result<(f64, f64)> {
        let mut enc = M2m::open("/dev/video11", "hardware H.264 encoder")?;
        let bpl = if fourcc == v4l2::fourcc(b"RGB3") { width * 3 } else { width };
        enc.set_fmt(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, width, height, fourcc, frame.len() as u32, bpl)?;
        enc.set_fmt(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, width, height, v4l2::PIX_FMT_H264, 2 << 20, 0)?;
        Self::configure_encoder(&enc, 30, 8_000_000)?;
        enc.setup_buffers(4, 4)?;
        let start = Instant::now();
        let (mut out, mut bytes) = (0u64, 0u64);
        while start.elapsed() < Duration::from_secs(seconds) {
            enc.queue_out(frame, Duration::from_millis(500))?;
            while let Some((i, n, _)) = enc.dq_cap(Duration::ZERO) {
                out += 1;
                bytes += n as u64;
                enc.requeue_cap(i)?;
            }
        }
        // drain what's still in flight
        while let Some((i, n, _)) = enc.dq_cap(Duration::from_millis(200)) {
            out += 1;
            bytes += n as u64;
            enc.requeue_cap(i)?;
        }
        let secs = start.elapsed().as_secs_f64();
        Ok((out as f64 / secs, bytes as f64 * 8.0 / secs / 1e6))
    }

    /// Ask for the next frame to be a keyframe (a receiver joined or lost packets).
    pub fn force_keyframe(&self) {
        let _ = self.enc.set_ctrl(v4l2::CID_MPEG_VIDEO_FORCE_KEY_FRAME, 1);
    }

    /// Feed one JPEG; returns whatever encoded frames are ready (usually one).
    pub fn encode(&mut self, jpeg: &[u8]) -> Result<Vec<EncodedFrame>> {
        if let Some(pool) = self.pool.as_mut() {
            for rgb in pool.push(jpeg) {
                self.enc.queue_out(&rgb?, Duration::from_millis(100))?;
            }
            return self.collect_encoded();
        }
        let dec = self.dec.as_mut().unwrap();
        dec.queue_out(jpeg, Duration::from_millis(100))?;
        // Give the decoder a moment, then handle its format handshake (the
        // first frame always triggers it: there are no capture buffers yet).
        let wait = if dec.cap.is_empty() { 500 } else { 20 };
        dec.poll(libc::POLLIN | libc::POLLPRI, wait);
        if let Some(f) = dec.handle_source_change()? {
            if f.bytesperline as usize * f.height as usize * 3 / 2 > self.yuv_len + 4096 || f.width != self.width {
                bail!(
                    "decoder switched to {}x{} (stride {}); restart with that size",
                    f.width,
                    f.height,
                    f.bytesperline
                );
            }
        }
        if dec.cap.is_empty() {
            return Ok(Vec::new()); // still waiting for the decoder's format
        }
        if let Some((i, n, _)) = dec.dq_cap(Duration::from_millis(100)) {
            let n = n.min(self.yuv_len);
            let raw = dec.cap_data(i, n).to_vec();
            dec.requeue_cap(i)?;
            self.enc.queue_out(&raw, Duration::from_millis(100))?;
        }
        self.collect_encoded()
    }

    fn collect_encoded(&mut self) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        // The encoder returns a frame a little after its input; take what's
        // ready (briefly waiting) and collect the rest on the next call,
        // instead of stalling the pipeline.
        let mut wait = Duration::from_millis(5);
        while let Some((i, n, flags)) = self.enc.dq_cap(wait) {
            if n > 0 {
                out.push(EncodedFrame {
                    data: self.enc.cap_data(i, n).to_vec(),
                    keyframe: flags & v4l2::BUF_FLAG_KEYFRAME != 0,
                });
            }
            self.enc.requeue_cap(i)?;
            wait = Duration::ZERO;
        }
        Ok(out)
    }
}

impl crate::encode::VideoEncoder for HwH264 {
    fn encode(&mut self, jpeg: &[u8]) -> Result<Vec<crate::encode::Encoded>> {
        Ok(HwH264::encode(self, jpeg)?
            .into_iter()
            .map(|f| crate::encode::Encoded { au: f.data, keyframe: f.keyframe })
            .collect())
    }
    fn force_keyframe(&mut self) {
        HwH264::force_keyframe(self)
    }
    fn describe(&self) -> String {
        format!(
            "Pi hardware H.264 ({} JPEG decode), {}x{}, {:.1} Mbit/s VBR",
            if self.dec.is_some() { "hardware" } else { "software" },
            self.width,
            self.height,
            self.bitrate as f64 / 1e6
        )
    }
}
