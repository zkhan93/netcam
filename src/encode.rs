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

#[cfg(feature = "h264")]
pub struct SoftH264 {
    enc: openh264::encoder::Encoder,
    rgb: Vec<u8>,
    bitrate: u32,
    want_key: bool,
}

#[cfg(feature = "h264")]
impl SoftH264 {
    pub fn new(fps: u32, bitrate: u32) -> Result<Self> {
        use openh264::encoder::{BitRate, EncoderConfig, FrameRate, IntraFramePeriod, Profile, RateControlMode, UsageType};
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 2));
        let enc = openh264::encoder::Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?;
        Ok(Self { enc, rgb: Vec::new(), bitrate, want_key: true })
    }
}

#[cfg(feature = "h264")]
impl VideoEncoder for SoftH264 {
    fn encode(&mut self, jpeg: &[u8]) -> Result<Vec<Encoded>> {
        let (w, h) = jpeg_to_rgb(jpeg, &mut self.rgb)?;
        let yuv = openh264::formats::YUVBuffer::from_rgb_source(openh264::formats::RgbSliceU8::new(&self.rgb, (w, h)));
        if std::mem::take(&mut self.want_key) {
            self.enc.force_intra_frame();
        }
        let bs = self.enc.encode(&yuv)?;
        let au = bs.to_vec();
        if au.is_empty() {
            return Ok(Vec::new());
        }
        let keyframe = crate::h264::is_keyframe(&au);
        Ok(vec![Encoded { au, keyframe }])
    }
    fn force_keyframe(&mut self) {
        self.want_key = true;
    }
    fn describe(&self) -> String {
        format!("OpenH264 software encoder, {:.1} Mbit/s", self.bitrate as f64 / 1e6)
    }
}
