//! netcam: share a camera over the network and show it as a native webcam.

mod camera;
mod capture;
mod control;
mod frame;
mod jpeg_tables;
mod recv;
mod rtp;
mod rtpjpeg;
mod rtpjpeg_pay;
mod send;
#[cfg(target_os = "linux")]
mod v4l2;

use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const HELP: &str = "\
netcam - share a camera over the network as a native webcam

USAGE:
    netcam send [OPTIONS]               (on the computer with the camera)
    netcam recv --from HOST [OPTIONS]   (on each computer that wants the webcam)

Receivers subscribe to the sender (heartbeat to its UDP control port every
second); the sender streams to all subscribers and closes the camera when
there are none.

SEND OPTIONS:
    --control-port N UDP port receivers subscribe on          [default: 5001]
    --to HOST:PORT   also stream to this receiver, always (no subscription);
                     repeat for several
    --source SRC     camera device, e.g. /dev/v4l/by-id/usb-046d_...-video-index0,
                     'auto' for the first USB camera, or 'test' for a
                     built-in test pattern                    [default: test]
    --size WxH       capture size to ask the camera for       [default: 1280x720]
    --fps N          capture frame rate to ask for            [default: 30]
    --mtu N          max RTP packet size in bytes             [default: 1400]
    --allow-slow-exposure  let the camera drop its frame rate in dim light
                     (brighter picture; netcam keeps the rate steady by default)

RECV OPTIONS:
    --from HOST[:PORT]  sender to subscribe to, e.g. pi-bot.local
                     (without it, only receives senders that use --to)
    --listen ADDR    UDP address to receive RTP/JPEG on       [default: 0.0.0.0:5000]
    --device PATH    virtual camera device (Linux)             [default: /dev/video10]
    --null           decode but don't write to a camera (testing)
    --size WxH       camera resolution apps see                [default: 1280x720]
    --fps N          camera frame rate apps see                [default: 30]
    --idle-ms N      show 'no signal' after N ms silence       [default: 1000]

    -v, --verbose    log every problem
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
    let mut to: Vec<String> = Vec::new();
    let mut source = "test".to_string();
    let mut mtu = 1400usize;
    let mut slow_exposure = false;
    let mut from: Option<String> = None;
    let mut control_port = control::DEFAULT_PORT;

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
            Long("to") => to.push(p.value()?.string()?),
            Long("source") => source = p.value()?.string()?,
            Long("mtu") => mtu = p.value()?.parse()?,
            Long("allow-slow-exposure") => slow_exposure = true,
            Long("from") => from = Some(p.value()?.string()?),
            Long("control-port") => control_port = p.value()?.parse()?,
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
                from,
                verbose,
            };
            let mut cam = open_camera(&device, null, size, fps)?;
            recv::run(&cfg, cam.as_mut())
        }
        Some("send") => {
            let to = to
                .iter()
                .map(|t| resolve(t))
                .collect::<Result<Vec<SocketAddr>>>()?;
            let mut factory = || open_source(&source, size, fps, !slow_exposure);
            send::run(&send::Config { to, control_port, mtu, verbose }, &mut factory)
        }
        _ => {
            eprint!("{HELP}");
            std::process::exit(2);
        }
    }
}

fn resolve(t: &str) -> Result<SocketAddr> {
    let with_port = if t.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        t.to_string()
    } else {
        format!("{t}:5000")
    };
    with_port
        .to_socket_addrs()
        .with_context(|| format!("resolving {t}"))?
        .next()
        .with_context(|| format!("no address for {t}"))
}

fn open_source(source: &str, size: frame::Size, fps: u32, steady_fps: bool) -> Result<Box<dyn capture::FrameSource>> {
    if source == "test" {
        eprintln!("netcam: source: test pattern {}x{} @ {fps}", size.width, size.height);
        return Ok(Box::new(capture::TestPattern::new(size, fps)));
    }
    #[cfg(target_os = "linux")]
    {
        let path = if source == "auto" { capture::linux::find_usb_camera()? } else { source.to_string() };
        let source = path.as_str();
        let cam = capture::linux::V4l2Mjpeg::open(source, size, fps, steady_fps)?;
        eprintln!(
            "netcam: source: \"{}\" {source}, MJPEG {}x{} @ {:.0} fps",
            cam.card, cam.size.width, cam.size.height, cam.fps
        );
        Ok(Box::new(cam))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = steady_fps;
        bail!("camera capture is Linux-only for now; use --source test")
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
