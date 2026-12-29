//! Zero-allocation-per-frame TCP host server for MVP 1 wired/LAN streaming.
//!
//! Pre-allocates reusable pixel and packet buffers once per session, enforces
//! `TCP_NODELAY`, responds immediately to `Ping` probes, injects `InputEvent`
//! packets into Linux `/dev/uinput` (when enabled), and emits compact QOI
//! dirty-rect updates plus separate `CursorMove` updates.

use crate::uinput::UInputStylus;
use screen_proto::input::{CursorMove, InputEvent};
use screen_proto::{
    caps, flags, qoi, ControlCmd, ControlPayload, DirtyRectHeader, HelloPayload, MsgType,
    PacketHeader, PingPayload, RectEncoding, StreamMode, HEADER_LEN,
};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

pub struct ServerConfig {
    pub bind: String,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub enable_uinput: bool,
    pub max_frames: Option<u64>,
}

pub fn run_server(cfg: ServerConfig) -> io::Result<()> {
    let listener = TcpListener::bind(&cfg.bind)?;
    println!(
        "screen_host listening on {} ({}x{} @ {} fps, uinput={})",
        cfg.bind, cfg.width, cfg.height, cfg.fps, cfg.enable_uinput
    );
    println!("For wired Android USB: adb reverse tcp:7777 tcp:7777");

    let mut stylus = if cfg.enable_uinput {
        match UInputStylus::create("screen_go Virtual Stylus") {
            Ok(s) => {
                println!("uinput virtual stylus ready");
                Some(s)
            }
            Err(e) => {
                eprintln!("warning: could not open /dev/uinput: {e} (continuing without input inject)");
                None
            }
        }
    } else {
        None
    };

    loop {
        let (stream, peer) = listener.accept()?;
        println!("client connected: {peer}");
        if let Err(e) = handle_client(stream, &cfg, &mut stylus) {
            eprintln!("client {peer} disconnected: {e}");
        }
        if cfg.max_frames.is_some() {
            return Ok(());
        }
    }
}

fn handle_client(
    mut stream: TcpStream,
    cfg: &ServerConfig,
    stylus: &mut Option<UInputStylus>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_millis(2)))?;

    let start = Instant::now();
    let mut seq: u32 = 0;

    // Wait briefly for client Hello (blocking read for handshake).
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hdr_buf = [0u8; HEADER_LEN];
    stream.read_exact(&mut hdr_buf)?;
    let hello_hdr = PacketHeader::decode(&hdr_buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if hello_hdr.msg_type != MsgType::Hello {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected Hello as first packet",
        ));
    }
    let mut hello_buf = [0u8; HelloPayload::LEN];
    stream.read_exact(&mut hello_buf)?;
    let client_hello = HelloPayload::decode(&hello_buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let width = if client_hello.width > 0 {
        client_hello.width.min(cfg.width)
    } else {
        cfg.width
    };
    let height = if client_hello.height > 0 {
        client_hello.height.min(cfg.height)
    } else {
        cfg.height
    };
    let fps = if client_hello.fps > 0 {
        client_hello.fps.min(cfg.fps).max(1)
    } else {
        cfg.fps.max(1)
    };
    let mut mode = client_hello.mode;
    let mut paused = false;

    println!(
        "handshake ok: {}x{} @ {} fps, mode={:?}, caps=0x{:x}",
        width, height, fps, mode, client_hello.caps
    );

    let ack = HelloPayload {
        width,
        height,
        fps,
        mode,
        reserved: 0,
        caps: caps::CODEC_RAW_BGRX
            | caps::CODEC_QOI_RGB
            | caps::FEAT_CURSOR_SPLIT
            | caps::FEAT_DIRTY_RECTS
            | caps::FEAT_INPUT_STYLUS,
        max_packet: 1350,
    };
    let mut ack_bytes = [0u8; HelloPayload::LEN];
    ack.encode(&mut ack_bytes);
    send_packet(
        &mut stream,
        MsgType::HelloAck,
        flags::WIRED_USB,
        &mut seq,
        elapsed_us(start),
        &ack_bytes,
    )?;

    // Switch to short non-stalling read timeout so the media loop stays crisp.
    stream.set_read_timeout(Some(Duration::from_millis(1)))?;

    // Pre-allocated reusable buffers (ZERO per-frame heap allocations).
    let rect_w: u16 = 128.min(width);
    let rect_h: u16 = 64.min(height);
    let rect_pixels = (rect_w as usize) * (rect_h as usize);
    let mut bgrx_buf = vec![0u8; rect_pixels * 4];
    let mut qoi_buf = vec![0u8; DirtyRectHeader::LEN + qoi::max_encoded_len(rect_pixels)];
    let mut recv_scratch = vec![0u8; 4096];

    let frame_interval = Duration::from_secs_f64(1.0 / (fps as f64));
    let mut next_frame = Instant::now();
    let mut frame_idx: u64 = 0;

    loop {
        // 1) Drain incoming Ping / InputEvent / Control packets first for minimum latency.
        drain_incoming(
            &mut stream,
            start,
            &mut seq,
            &mut recv_scratch,
            &mut mode,
            &mut paused,
            stylus,
        )?;

        if let Some(max) = cfg.max_frames {
            if frame_idx >= max {
                return Ok(());
            }
        }

        // 2) Wait until next frame deadline.
        let now = Instant::now();
        if now < next_frame {
            let sleep_for = (next_frame - now).min(Duration::from_millis(1));
            std::thread::sleep(sleep_for);
            continue;
        }
        next_frame += frame_interval;
        if next_frame < now {
            next_frame = now + frame_interval;
        }

        // 3) Pad-only or paused mode = 0% video encode CPU.
        if paused || mode == StreamMode::PadOnly {
            frame_idx += 1;
            continue;
        }

        // 4) Emit separate lightweight hardware cursor update (8 bytes).
        let cx = ((frame_idx * 913) % 65536) as u16;
        let cy = ((frame_idx * 421) % 65536) as u16;
        let cursor = CursorMove {
            x: cx,
            y: cy,
            flags: CursorMove::FLAG_VISIBLE,
            shape_id: 1,
        };
        let mut cursor_bytes = [0u8; CursorMove::LEN];
        cursor.encode(&mut cursor_bytes);
        send_packet(
            &mut stream,
            MsgType::CursorMove,
            flags::WIRED_USB,
            &mut seq,
            elapsed_us(start),
            &cursor_bytes,
        )?;

        // 5) Emit crisp QOI-encoded moving dirty rectangle (stands in for PipeWire
        //    damage region until pipewire-devel is installed on this Fedora box).
        fill_test_dirty_rect(&mut bgrx_buf, rect_w, rect_h, frame_idx);
        let qoi_len = qoi::encode_bgrx(&bgrx_buf, rect_pixels, &mut qoi_buf[DirtyRectHeader::LEN..])
            .ok_or_else(|| io::Error::other("qoi encode buffer too small"))?;

        let rx = ((frame_idx * 7) % (width.saturating_sub(rect_w).max(1) as u64)) as u16;
        let ry = ((frame_idx * 3) % (height.saturating_sub(rect_h).max(1) as u64)) as u16;
        let rect_hdr = DirtyRectHeader {
            x: rx,
            y: ry,
            w: rect_w,
            h: rect_h,
            encoding: RectEncoding::QoiRgb,
            reserved: [0; 3],
        };
        let mut rh_bytes = [0u8; DirtyRectHeader::LEN];
        rect_hdr.encode(&mut rh_bytes);
        qoi_buf[..DirtyRectHeader::LEN].copy_from_slice(&rh_bytes);

        let pkt_flags = flags::WIRED_USB | if frame_idx == 0 { flags::KEYFRAME } else { 0 };
        send_packet(
            &mut stream,
            MsgType::DirtyRect,
            pkt_flags,
            &mut seq,
            elapsed_us(start),
            &qoi_buf[..DirtyRectHeader::LEN + qoi_len],
        )?;

        frame_idx += 1;
    }
}

fn drain_incoming(
    stream: &mut TcpStream,
    start: Instant,
    seq: &mut u32,
    scratch: &mut [u8],
    mode: &mut StreamMode,
    paused: &mut bool,
    stylus: &mut Option<UInputStylus>,
) -> io::Result<()> {
    let mut hdr_buf = [0u8; HEADER_LEN];
    loop {
        match stream.read(&mut hdr_buf[..1]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed")),
            Ok(_) => {}
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        }

        // Complete the remaining 15 header bytes cleanly.
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.read_exact(&mut hdr_buf[1..])?;
        let hdr = PacketHeader::decode(&hdr_buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let plen = hdr.payload_len as usize;
        if plen > scratch.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incoming payload exceeds scratch buffer",
            ));
        }
        if plen > 0 {
            stream.read_exact(&mut scratch[..plen])?;
        }
        stream.set_read_timeout(Some(Duration::from_millis(1)))?;

        match hdr.msg_type {
            MsgType::Ping => {
                let ping = PingPayload::decode(&scratch[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let mut pong_bytes = [0u8; PingPayload::LEN];
                ping.encode(&mut pong_bytes);
                send_packet(
                    stream,
                    MsgType::Pong,
                    flags::WIRED_USB,
                    seq,
                    elapsed_us(start),
                    &pong_bytes,
                )?;
            }
            MsgType::InputEvent => {
                let ev = InputEvent::decode(&scratch[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                if let Some(dev) = stylus.as_mut() {
                    let _ = dev.inject(&ev);
                }
            }
            MsgType::Control => {
                let ctrl = ControlPayload::decode(&scratch[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                if ctrl.cmd == ControlCmd::SetMode as u8 {
                    if let Ok(m) = StreamMode::from_u8(ctrl.arg) {
                        *mode = m;
                    }
                } else if ctrl.cmd == ControlCmd::Pause as u8 {
                    *paused = true;
                } else if ctrl.cmd == ControlCmd::Resume as u8 {
                    *paused = false;
                }
            }
            _ => {}
        }
    }
}

#[inline]
fn send_packet(
    stream: &mut TcpStream,
    msg_type: MsgType,
    pkt_flags: u8,
    seq: &mut u32,
    timestamp_us: u32,
    payload: &[u8],
) -> io::Result<()> {
    let hdr = PacketHeader::new(msg_type, pkt_flags, *seq, timestamp_us, payload.len() as u32);
    *seq = seq.wrapping_add(1);
    let mut hdr_bytes = [0u8; HEADER_LEN];
    hdr.encode(&mut hdr_bytes);
    stream.write_all(&hdr_bytes)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

#[inline]
fn elapsed_us(start: Instant) -> u32 {
    start.elapsed().as_micros() as u32
}

/// Generates a deterministic crisp-text-like pattern (high-compression flat bg
/// + sharp vertical/horizontal bars) to benchmark QOI encoding & decode speed.
fn fill_test_dirty_rect(bgrx: &mut [u8], w: u16, h: u16, frame_idx: u64) {
    let wf = w as usize;
    let hf = h as usize;
    let stripe = (frame_idx as usize) % wf.max(1);
    for y in 0..hf {
        let is_bar = (y / 8) % 2 == 0;
        for x in 0..wf {
            let idx = (y * wf + x) * 4;
            let (b, g, r) = if x == stripe || x == (stripe + 1) % wf {
                (90, 220, 255)
            } else if is_bar && (x % 16) < 2 {
                (230, 230, 235)
            } else {
                (28, 28, 34)
            };
            bgrx[idx] = b;
            bgrx[idx + 1] = g;
            bgrx[idx + 2] = r;
            bgrx[idx + 3] = 0xFF;
        }
    }
}
