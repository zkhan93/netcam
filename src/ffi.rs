//! C API (see `include/netcam.h`): run the receiver inside another process,
//! such as the macOS Camera Extension, delivering frames through a callback.

use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::camera::CameraOutput;
use crate::frame::Size;
use crate::recv;

pub type FrameCallback =
    extern "C" fn(ctx: *mut c_void, yuyv: *const u8, width: u32, height: u32, bytes_per_row: u32);

pub const PIXEL_YUYV: u32 = 0;
pub const PIXEL_UYVY: u32 = 1;

struct CallbackOutput {
    size: Size,
    cb: FrameCallback,
    ctx: usize, // *mut c_void, carried across the thread boundary
    uyvy: Option<Vec<u8>>,
}

impl CameraOutput for CallbackOutput {
    fn size(&self) -> Size {
        self.size
    }
    fn write_frame(&mut self, yuyv: &[u8]) -> anyhow::Result<()> {
        let data = match self.uyvy.as_mut() {
            Some(buf) => {
                buf.resize(yuyv.len(), 0);
                for (d, s) in buf.chunks_exact_mut(2).zip(yuyv.chunks_exact(2)) {
                    d[0] = s[1];
                    d[1] = s[0];
                }
                buf.as_slice()
            }
            None => yuyv,
        };
        (self.cb)(self.ctx as *mut c_void, data.as_ptr(), self.size.width, self.size.height, self.size.width * 2);
        Ok(())
    }
}

pub struct Receiver {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

unsafe fn opt_str(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller passes a NUL-terminated string (see netcam.h).
        Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }
}

/// # Safety
/// `listen`/`from` must be NULL or NUL-terminated strings; `cb` must be safe to
/// call from another thread with `ctx` until `netcam_receiver_stop` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_receiver_start(
    listen: *const c_char,
    from: *const c_char,
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: u32,
    cb: Option<FrameCallback>,
    ctx: *mut c_void,
) -> *mut Receiver {
    let Some(cb) = cb else { return std::ptr::null_mut() };
    let listen = unsafe { opt_str(listen) }.unwrap_or_else(|| "0.0.0.0:5000".into());
    let from = unsafe { opt_str(from) };
    if width == 0 || height == 0 || width % 2 != 0 || fps == 0 || pixel_format > PIXEL_UYVY {
        eprintln!("netcam: bad size/fps {width}x{height}@{fps}");
        return std::ptr::null_mut();
    }
    let Ok(listen) = listen.parse() else {
        eprintln!("netcam: bad listen address {listen}");
        return std::ptr::null_mut();
    };
    // Bind here, not in the thread, so the caller gets NULL for a busy port.
    let sock = match recv::bind(listen) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("netcam: {e:#}");
            return std::ptr::null_mut();
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let cfg = recv::Config {
        listen,
        fps,
        idle: Duration::from_millis(1000),
        from,
        verbose: false,
        measure: false,
        stop: Some(stop.clone()),
    };
    let uyvy = (pixel_format == PIXEL_UYVY).then(Vec::new);
    let mut out = CallbackOutput { size: Size { width, height }, cb, ctx: ctx as usize, uyvy };
    let thread = std::thread::Builder::new()
        .name("netcam-recv".into())
        .spawn(move || {
            if let Err(e) = recv::run_with_socket(&cfg, sock, &mut out) {
                eprintln!("netcam: receiver stopped: {e:#}");
            }
        });
    match thread {
        Ok(t) => Box::into_raw(Box::new(Receiver { stop, thread: Some(t) })),
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `r` must be NULL or a pointer returned by `netcam_receiver_start`, not yet stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_receiver_stop(r: *mut Receiver) {
    if r.is_null() {
        return;
    }
    let mut r = unsafe { Box::from_raw(r) };
    r.stop.store(true, Ordering::Relaxed);
    if let Some(t) = r.thread.take() {
        let _ = t.join();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn netcam_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

// ---- Network microphone (macOS Core Audio plug-in) ----

/// A running network-microphone receiver (see `audio_rx.rs`).
pub struct Audio {
    shared: Arc<crate::audio_rx::Shared>,
    reader: std::cell::UnsafeCell<crate::audio_rx::Reader>,
    net: Option<JoinHandle<()>>,
}

/// # Safety
/// `listen`/`from`: NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_audio_start(
    listen: *const c_char,
    from: *const c_char,
    out_rate: u32,
    latency_ms: u32,
) -> *mut Audio {
    use crate::audio_rx;
    let listen = unsafe { opt_str(listen) }.unwrap_or_else(|| format!("0.0.0.0:{}", crate::control::DEFAULT_AUDIO_PORT));
    let Ok(listen) = listen.parse() else { return std::ptr::null_mut() };
    if out_rate == 0 || latency_ms == 0 {
        return std::ptr::null_mut();
    }
    let shared = audio_rx::new_shared(1000);
    let cfg = audio_rx::Config { listen, from: unsafe { opt_str(from) }, linger: Duration::from_secs(10) };
    let net = match audio_rx::spawn_network(cfg, shared.clone()) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("netcam: audio: {e:#}");
            return std::ptr::null_mut();
        }
    };
    let reader = audio_rx::Reader::new(shared.clone(), out_rate, latency_ms);
    Box::into_raw(Box::new(Audio { shared, reader: std::cell::UnsafeCell::new(reader), net: Some(net) }))
}

/// # Safety
/// `a` from `netcam_audio_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_audio_set_active(a: *mut Audio, active: i32) {
    if let Some(a) = unsafe { a.as_ref() } {
        a.shared.active.store(active != 0, Ordering::Relaxed);
    }
}

/// # Safety
/// `a` from `netcam_audio_start`; `out` has room for `frames * 2` floats.
/// Call from one thread only (the audio IO thread). Real-time safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_audio_read(a: *mut Audio, out: *mut f32, frames: u32) -> u32 {
    let (Some(a), false) = (unsafe { a.as_ref() }, out.is_null()) else { return 0 };
    let out = unsafe { std::slice::from_raw_parts_mut(out, frames as usize * crate::audio_rx::OUT_CHANNELS) };
    unsafe { &mut *a.reader.get() }.read(out) as u32
}

/// Counters since start: packets received, packets lost, buffer underruns.
/// # Safety
/// `a` from `netcam_audio_start`; out pointers may be NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_audio_stats(a: *mut Audio, packets: *mut u64, lost: *mut u64, underruns: *mut u64) {
    let Some(a) = (unsafe { a.as_ref() }) else { return };
    for (p, v) in [(packets, &a.shared.packets), (lost, &a.shared.lost_packets), (underruns, &a.shared.underruns)] {
        if !p.is_null() {
            unsafe { *p = v.load(Ordering::Relaxed) };
        }
    }
}

/// # Safety
/// `a` NULL or from `netcam_audio_start`, not yet stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netcam_audio_stop(a: *mut Audio) {
    if a.is_null() {
        return;
    }
    let mut a = unsafe { Box::from_raw(a) };
    a.shared.stop.store(true, Ordering::Relaxed);
    if let Some(t) = a.net.take() {
        let _ = t.join();
    }
}
