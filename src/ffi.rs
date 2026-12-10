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
