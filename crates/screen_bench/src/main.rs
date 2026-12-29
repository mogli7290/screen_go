//! Lightweight mock tablet client for end-to-end latency & protocol verification.
//!
//! Connects to `screen_host`, negotiates `Hello`/`HelloAck`, sends `Ping` probes
//! and simulated passive-stylus `InputEvent`s, decodes incoming QOI dirty rects
//! and `CursorMove` packets, and prints real RTT + throughput metrics.

use screen_proto::input::{CursorMove, InputEvent, TouchAction};
use screen_proto::{
    caps, flags, qoi, DirtyRectHeader, HelloPayload, MsgType, PacketHeader, PingPayload,
    RectEncoding, StreamMode, DEFAULT_PORT, HEADER_LEN,
};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut addr = format!("127.0.0.1:{DEFAULT_PORT}");
    let mut target_rects: u64 = 60;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--connect" => addr = args.next().expect("missing --connect value"),
            "--rects" => {
                target_rects = args
                    .next()
                    .expect("missing --rects value")
                    .parse()
                    .expect("invalid --rects");
            }
            other => {
                eprintln!("unknown arg: {other}");
                std::process::exit(2);
            }
        }
    }

    if let Err(e) = run(&addr, target_rects) {
        eprintln!("bench error: {e}");
        std::process::exit(1);
    }
}

fn run(addr: &str, target_rects: u64) -> io::Result<()> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;

    let start = Instant::now();
    let mut seq: u32 = 0;

    // 1) Send Hello.
    let hello = HelloPayload {
        width: 1280,
        height: 800,
        fps: 60,
        mode: StreamMode::Mirror,
        reserved: 0,
        caps: caps::CODEC_QOI_RGB | caps::FEAT_CURSOR_SPLIT | caps::FEAT_INPUT_STYLUS,
        max_packet: 1350,
    };
    let mut hello_bytes = [0u8; HelloPayload::LEN];
    hello.encode(&mut hello_bytes);
    send_packet(&mut stream, MsgType::Hello, flags::WIRED_USB, &mut seq, elapsed_us(start), &hello_bytes)?;

    // 2) Wait for HelloAck.
    let mut hdr_buf = [0u8; HEADER_LEN];
    let mut payload = vec![0u8; 64 * 1024];
    let mut decode_buf = vec![0u8; 128 * 64 * 4];

    let mut rects_ok = 0u64;
    let mut cursors_ok = 0u64;
    let mut bytes_rx = 0u64;
    let mut rtts_us = Vec::with_capacity(64);
    let mut last_ping = Instant::now() - Duration::from_secs(1);

    while rects_ok < target_rects {
        if last_ping.elapsed() >= Duration::from_millis(100) {
            let ping = PingPayload {
                client_ts_us: start.elapsed().as_micros() as u64,
            };
            let mut pb = [0u8; PingPayload::LEN];
            ping.encode(&mut pb);
            send_packet(&mut stream, MsgType::Ping, flags::WIRED_USB, &mut seq, elapsed_us(start), &pb)?;

            // Also send a synthetic stylus move packet to test back-channel.
            let ev = InputEvent {
                pointer_id: 0,
                action: if rects_ok == 0 {
                    TouchAction::Down
                } else {
                    TouchAction::Move
                },
                tool: InputEvent::TOOL_STYLUS,
                flags: InputEvent::FLAG_SIMULATED_PRESSURE,
                x: ((rects_ok * 900) % 65536) as u16,
                y: 32768,
                pressure: 32768,
                dt_us: 16_666,
            };
            let mut eb = [0u8; InputEvent::LEN];
            ev.encode(&mut eb);
            send_packet(
                &mut stream,
                MsgType::InputEvent,
                flags::WIRED_USB,
                &mut seq,
                elapsed_us(start),
                &eb,
            )?;
            last_ping = Instant::now();
        }

        stream.read_exact(&mut hdr_buf)?;
        let hdr = PacketHeader::decode(&hdr_buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let plen = hdr.payload_len as usize;
        if plen > payload.len() {
            payload.resize(plen, 0);
        }
        if plen > 0 {
            stream.read_exact(&mut payload[..plen])?;
        }
        bytes_rx += (HEADER_LEN + plen) as u64;

        match hdr.msg_type {
            MsgType::HelloAck => {
                let ack = HelloPayload::decode(&payload[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                println!(
                    "connected: {}x{} @ {} fps, mode={:?}, caps=0x{:x}",
                    ack.width, ack.height, ack.fps, ack.mode, ack.caps
                );
            }
            MsgType::Pong => {
                let pong = PingPayload::decode(&payload[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let now_us = start.elapsed().as_micros() as u64;
                rtts_us.push(now_us.saturating_sub(pong.client_ts_us));
            }
            MsgType::CursorMove => {
                let _c = CursorMove::decode(&payload[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                cursors_ok += 1;
            }
            MsgType::DirtyRect => {
                let rh = DirtyRectHeader::decode(&payload[..plen])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let px_count = (rh.w as usize) * (rh.h as usize);
                let needed = px_count * 4;
                if decode_buf.len() < needed {
                    decode_buf.resize(needed, 0);
                }
                if rh.encoding == RectEncoding::QoiRgb {
                    let enc = &payload[DirtyRectHeader::LEN..plen];
                    qoi::decode_to_bgrx(enc, px_count, &mut decode_buf[..needed])
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad qoi"))?;
                }
                rects_ok += 1;
            }
            _ => {}
        }
    }

    let elapsed_s = start.elapsed().as_secs_f64();
    let fps = rects_ok as f64 / elapsed_s;
    let avg_rtt_us = if rtts_us.is_empty() {
        0.0
    } else {
        rtts_us.iter().sum::<u64>() as f64 / rtts_us.len() as f64
    };
    let min_rtt_us = rtts_us.iter().copied().min().unwrap_or(0);
    let max_rtt_us = rtts_us.iter().copied().max().unwrap_or(0);
    println!(
        "ok: rects={rects_ok} cursors={cursors_ok} fps={fps:.1} rx={} KB | rtt min={} us avg={:.0} us max={} us ({} pings)",
        bytes_rx / 1024,
        min_rtt_us,
        avg_rtt_us,
        max_rtt_us,
        rtts_us.len()
    );
    Ok(())
}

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
