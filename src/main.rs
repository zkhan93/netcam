//! netcam: show a network camera stream as a webcam plugged into this computer.

mod camera;
mod frame;
mod jpeg_tables;
mod recv;
mod rtp;
mod rtpjpeg;

use std::time::Duration;

use anyhow::{Result, bail};

const HELP: &str = "\
netcam - show a network camera stream as a native webcam

USAGE:
    netcam recv [OPTIONS]

OPTIONS:
    --listen ADDR    UDP address to receive RTP/JPEG on   [default: 0.0.0.0:5000]
    --device PATH    virtual camera device (Linux)         [default: /dev/video10]
    --null           decode but don't write to a camera (testing)
    --size WxH       camera resolution apps see            [default: 1280x720]
    --fps N          camera frame rate apps see            [default: 30]
    --idle-ms N      show 'no signal' after N ms silence   [default: 1000]
    -v, --verbose    log every problem and periodic stats
    -h, --help       this help
    -V, --version    version
";

fn main() -> Result<()> {
    use lexopt::prelude::*;
    let mut p = lexopt::Parser::from_env();
    let mut cmd = None;
    let mut listen = "0.0.0.0:5000".to_string();
    let mut device = "/dev/video10".to_string();
    let mut null = false;
    let mut size: frame::Size = "1280x720".parse().unwrap();
    let mut fps = 30u32;
    let mut idle_ms = 1000u64;
    let mut verbose = false;

    while let Some(arg) = p.next()? {
        match arg {
            Short('h') | Long("help") => {
                print!("{HELP}");
                return Ok(());
            }
            Short('V') | Long("version") => {
                println!("netcam {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Long("listen") => listen = p.value()?.string()?,
            Long("device") => device = p.value()?.string()?,
            Long("null") => null = true,
            Long("size") => size = p.value()?.string()?.parse().map_err(anyhow::Error::msg)?,
            Long("fps") => fps = p.value()?.parse()?,
            Long("idle-ms") => idle_ms = p.value()?.parse()?,
            Short('v') | Long("verbose") => verbose = true,
            Value(v) if cmd.is_none() => cmd = Some(v.string()?),
            _ => return Err(arg.unexpected().into()),
        }
    }
    if fps == 0 {
        bail!("--fps must be at least 1");
    }

    match cmd.as_deref() {
        Some("recv") => {
            let cfg = recv::Config {
                listen: listen.parse()?,
                fps,
                idle: Duration::from_millis(idle_ms),
                verbose,
            };
            let mut cam = open_camera(&device, null, size, fps)?;
            recv::run(&cfg, cam.as_mut())
        }
        _ => {
            eprint!("{HELP}");
            std::process::exit(2);
        }
    }
}

fn open_camera(device: &str, null: bool, size: frame::Size, fps: u32) -> Result<Box<dyn camera::CameraOutput>> {
    if null {
        return Ok(Box::new(camera::NullOutput(size)));
    }
    #[cfg(target_os = "linux")]
    {
        let cam = camera::linux::Loopback::open(device, size, fps)?;
        eprintln!("netcam: camera \"{}\" at {device}", cam.card);
        Ok(Box::new(cam))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, fps);
        bail!("no virtual camera backend for this OS yet; use --null");
    }
}
