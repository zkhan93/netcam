//! Video encoders for `netcam send`: camera JPEG in, H.264 access units out.
//! - Pi 4 hardware (`m2m.rs`): hardware or software JPEG decode, hardware
//!   H.264 encode.
//! - OpenH264 in software (feature "h264"): for tests and for senders without
//!   hardware.

use anyhow::Result;

pub struct Encoded {
    /// H.264 access unit, Annex-B (start codes included).
    pub au: Vec<u8>,
    pub keyframe: bool,
}

pub trait VideoEncoder: Send {
    fn encode(&mut self, jpeg: &[u8]) -> Result<Vec<Encoded>>;
    fn force_keyframe(&mut self);
    fn describe(&self) -> String;
}

/// Decode a JPEG to packed RGB with zune-jpeg; returns (width, height).
pub fn jpeg_to_rgb(jpeg: &[u8], rgb: &mut Vec<u8>) -> Result<(usize, usize)> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_strict_mode(false);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), opts);
    d.decode_headers().map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (w, h) = d.dimensions().ok_or_else(|| anyhow::anyhow!("no dimensions"))?;
    rgb.resize(d.output_buffer_size().unwrap_or(0), 0);
    d.decode_into(rgb).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok((w, h))
}

/// Software JPEG decode on several cores: frames are decoded in parallel and
/// handed on in order. One frame takes as long as ever to decode (latency),
/// but N threads decode N frames at once (throughput). `work` turns a JPEG
/// into whatever the encoder wants (RGB for the Pi encoder, I420 for
/// OpenH264); its scratch buffer lives as long as the thread.
pub struct DecodePool<T: Send + 'static> {
    jobs: Option<std::sync::mpsc::Sender<(u64, Vec<u8>)>>,
    done: std::sync::mpsc::Receiver<(u64, Result<T>)>,
    workers: Vec<std::thread::JoinHandle<()>>,
    next_in: u64,
    next_out: u64,
    ready: std::collections::BTreeMap<u64, Result<T>>,
    threads: usize,
}

impl<T: Send + 'static> DecodePool<T> {
    pub fn new(threads: usize, work: impl Fn(&[u8], &mut Vec<u8>) -> Result<T> + Send + Sync + 'static) -> Self {
        let threads = threads.max(1);
        let (jtx, jrx) = std::sync::mpsc::channel::<(u64, Vec<u8>)>();
        let (dtx, drx) = std::sync::mpsc::channel();
        let jrx = std::sync::Arc::new(std::sync::Mutex::new(jrx));
        let work = std::sync::Arc::new(work);
        let workers = (0..threads)
            .map(|i| {
                let (jrx, dtx, work) = (jrx.clone(), dtx.clone(), work.clone());
                std::thread::Builder::new()
                    .name(format!("jpeg-decode-{i}"))
                    .spawn(move || {
                        let mut scratch = Vec::new();
                        loop {
                            let Ok((seq, jpeg)) = jrx.lock().unwrap().recv() else { return };
                            if dtx.send((seq, work(&jpeg, &mut scratch))).is_err() {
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
    pub fn push(&mut self, jpeg: &[u8]) -> Vec<Result<T>> {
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

impl<T: Send + 'static> Drop for DecodePool<T> {
    fn drop(&mut self) {
        self.jobs.take();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

#[cfg(feature = "h264")]
pub struct SoftH264 {
    enc: openh264::encoder::Encoder,
    /// JPEG -> I420 on worker threads; only OpenH264 runs on the caller's.
    pool: DecodePool<openh264::formats::YUVBuffer>,
    bitrate: u32,
    threads: usize,
    want_key: bool,
}

#[cfg(feature = "h264")]
impl SoftH264 {
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32, decode_threads: usize) -> Result<Self> {
        use openh264::encoder::{BitRate, EncoderConfig, FrameRate, IntraFramePeriod, Profile, RateControlMode, UsageType};
        // Slices of at most ~1200 bytes let OpenH264 encode one frame on
        // several cores (it threads per slice) and each slice fits one RTP
        // packet, so a lost packet damages a strip, not the whole frame.
        // Pi 5, real C920 at 1080p30: 72 ms/frame on one thread before, 19 ms
        // with this and the decode pool; medium complexity kept for quality.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) as u16;
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 2))
            .num_threads(cores)
            .max_slice_len(1200);
        let enc = openh264::encoder::Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?;
        let pool = DecodePool::new(decode_threads, move |jpeg, rgb| {
            let (w, h) = jpeg_to_rgb(jpeg, rgb)?;
            if (w as u32, h as u32) != (width, height) {
                anyhow::bail!("camera sent {w}x{h}, encoder set up for {width}x{height}");
            }
            Ok(openh264::formats::YUVBuffer::from_rgb8_source(openh264::formats::RgbSliceU8::new(rgb, (w, h))))
        });
        Ok(Self { enc, pool, bitrate, threads: decode_threads.max(1), want_key: true })
    }
}

#[cfg(feature = "h264")]
impl VideoEncoder for SoftH264 {
    fn encode(&mut self, jpeg: &[u8]) -> Result<Vec<Encoded>> {
        let mut out = Vec::new();
        for yuv in self.pool.push(jpeg) {
            let yuv = yuv?;
            if std::mem::take(&mut self.want_key) {
                self.enc.force_intra_frame();
            }
            let au = self.enc.encode(&yuv)?.to_vec();
            if !au.is_empty() {
                let keyframe = crate::h264::is_keyframe(&au);
                out.push(Encoded { au, keyframe });
            }
        }
        Ok(out)
    }
    fn force_keyframe(&mut self) {
        self.want_key = true;
    }
    fn describe(&self) -> String {
        format!(
            "OpenH264 software encoder ({} JPEG decode threads), {:.1} Mbit/s",
            self.threads,
            self.bitrate as f64 / 1e6
        )
    }
}
