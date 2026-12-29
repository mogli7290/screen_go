//! Embedded HTTP + WebSocket streaming server for zero-install tablet use
//! over USB (`adb reverse tcp:7777 tcp:7777`) or 5 GHz Wi-Fi.
//!
//! Spawns `tools/portal_capture.py` (supports both low-latency H.264 Annex-B
//! for WebCodecs hardware decode on Android AND QuickSync/SW JPEG fallback).
//! For H.264, keeps a bounded 16-frame ring + latest cached IDR keyframe so
//! active clients never corrupt P-frame chains and late-joiners see frame 1 immediately.

use crate::uinput::UInputStylus;
use crate::ws;
use screen_proto::input::InputEvent;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const INDEX_HTML: &str = include_str!("web_client.html");

const KIND_H264_P: u8 = 0;
const KIND_H264_IDR: u8 = 1;
const KIND_JPEG: u8 = 2;

const MAX_H264_RING: usize = 16;

pub struct WebConfig {
    pub bind: String,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub quality: u8,
    pub codec: String,        // "h264" | "jpeg"
    pub capture_mode: String, // "mirror" | "extend" | "test"
    pub output: Option<String>, // output name for wlr mode (e.g. "DVI-I-4")
    pub enable_uinput: bool,
}

#[derive(Clone)]
struct EncodedPacket {
    seq: u64,
    kind: u8,
    data: Arc<[u8]>,
}

#[derive(Default)]
struct StreamBuffer {
    next_seq: u64,
    ring: VecDeque<EncodedPacket>,
    last_idr: Option<EncodedPacket>,
    last_jpeg: Option<EncodedPacket>,
}

struct SharedState {
    stream: Mutex<StreamBuffer>,
    paused: AtomicBool,
    pad_only: AtomicBool,
    stylus: Mutex<Option<UInputStylus>>,
}

pub fn run_web(cfg: WebConfig) -> io::Result<()> {
    let stylus = if cfg.enable_uinput {
        match UInputStylus::create("screen_go Virtual Stylus") {
            Ok(s) => {
                println!("uinput virtual stylus ready");
                Some(s)
            }
            Err(e) => {
                eprintln!("warning: /dev/uinput unavailable: {e}");
                None
            }
        }
    } else {
        None
    };

    let state = Arc::new(SharedState {
        stream: Mutex::new(StreamBuffer::default()),
        paused: AtomicBool::new(false),
        pad_only: AtomicBool::new(false),
        stylus: Mutex::new(stylus),
    });

    let script = find_capture_script();
    let mut child = spawn_capture(&script, &cfg)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("capture stdout missing"))?;

    let child_arc = Arc::new(Mutex::new(child));
    let cap_child = Arc::clone(&child_arc);
    let cap_state = Arc::clone(&state);
    thread::spawn(move || {
        if let Err(e) = capture_reader(stdout, cap_state) {
            eprintln!("capture stream ended: {e}");
        }
        if let Ok(mut ch) = cap_child.lock() {
            if let Ok(status) = ch.wait() {
                eprintln!("capture process exited: {status}");
            }
        }
    });

    let listener = TcpListener::bind(&cfg.bind)?;
    println!(
        "screen_host web listening on http://{} (mode={}, codec={}, {}x{} @ {} fps, q={}, output={:?}, uinput={})",
        cfg.bind,
        cfg.capture_mode,
        cfg.codec,
        cfg.width,
        cfg.height,
        cfg.fps,
        cfg.quality,
        cfg.output,
        cfg.enable_uinput
    );

    let result = accept_loop(&listener, &state);
    if let Ok(mut ch) = child_arc.lock() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    result
}

fn find_capture_script() -> String {
    let candidates = ["tools/portal_capture.py", "../tools/portal_capture.py"];
    for c in candidates {
        if std::path::Path::new(c).exists() {
            return c.to_string();
        }
    }
    "tools/portal_capture.py".to_string()
}

fn spawn_capture(script: &str, cfg: &WebConfig) -> io::Result<Child> {
    let mut cmd = Command::new("python3");
    cmd.arg(script)
        .arg("--mode")
        .arg(&cfg.capture_mode)
        .arg("--codec")
        .arg(&cfg.codec)
        .arg("--width")
        .arg(cfg.width.to_string())
        .arg("--height")
        .arg(cfg.height.to_string())
        .arg("--fps")
        .arg(cfg.fps.to_string())
        .arg("--quality")
        .arg(cfg.quality.to_string());
    if let Some(out) = &cfg.output {
        cmd.arg("--output").arg(out);
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
}

fn capture_reader(mut stdout: impl Read, state: Arc<SharedState>) -> io::Result<()> {
    let mut hdr = [0u8; 5]; // [u32 LE len][u8 kind]
    loop {
        stdout.read_exact(&mut hdr)?;
        let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let kind = hdr[4];
        if len == 0 || len > 8 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad frame length: {len}"),
            ));
        }
        let mut buf = vec![0u8; len];
        stdout.read_exact(&mut buf)?;
        let data: Arc<[u8]> = Arc::from(buf);

        let mut st = state.stream.lock().unwrap();
        let seq = st.next_seq;
        st.next_seq = st.next_seq.wrapping_add(1);
        let pkt = EncodedPacket { seq, kind, data };

        match kind {
            KIND_H264_IDR => {
                st.last_idr = Some(pkt.clone());
                st.ring.push_back(pkt);
                while st.ring.len() > MAX_H264_RING {
                    st.ring.pop_front();
                }
            }
            KIND_H264_P => {
                st.ring.push_back(pkt);
                while st.ring.len() > MAX_H264_RING {
                    st.ring.pop_front();
                }
            }
            KIND_JPEG => {
                st.last_jpeg = Some(pkt);
            }
            _ => {}
        }
    }
}

fn accept_loop(listener: &TcpListener, state: &Arc<SharedState>) -> io::Result<()> {
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let st = Arc::clone(state);
                thread::spawn(move || {
                    if let Err(e) = handle_http_or_ws(stream, st) {
                        eprintln!("client closed: {e}");
                    }
                });
            }
            Err(e) => eprintln!("accept error: {e}"),
        }
    }
    Ok(())
}

fn handle_http_or_ws(mut stream: TcpStream, state: Arc<SharedState>) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;

    let mut req_buf = [0u8; 4096];
    let n = stream.read(&mut req_buf)?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&req_buf[..n]);
    let first_line = req.lines().next().unwrap_or("");

    if first_line.starts_with("GET /ws ") {
        let mut ws_key = None;
        for line in req.lines() {
            if let Some(rest) = line
                .strip_prefix("Sec-WebSocket-Key:")
                .or_else(|| line.strip_prefix("sec-websocket-key:"))
            {
                ws_key = Some(rest.trim());
                break;
            }
        }
        let Some(key) = ws_key else {
            stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        };
        let accept = ws::compute_accept_key(key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(resp.as_bytes())?;
        println!("tablet ws connected");
        return ws_session(stream, state);
    }

    let body = INDEX_HTML.as_bytes();
    let resp = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.write_all(body)?;
    Ok(())
}

fn ws_session(mut stream: TcpStream, state: Arc<SharedState>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(1)))?;

    let mut need_idr = true;
    let mut last_seq: Option<u64> = None;
    let mut recv_buf = Vec::with_capacity(256);
    let mut send_buf = Vec::with_capacity(256 * 1024);
    let mut last_send = Instant::now();

    loop {
        // 1) Drain incoming ping/control/stylus packets immediately.
        loop {
            match ws::read_frame(&mut stream, &mut recv_buf)? {
                None => break,
                Some(ws::OP_CLOSE) => {
                    let _ = ws::write_frame(&mut stream, ws::OP_CLOSE, &[]);
                    return Ok(());
                }
                Some(ws::OP_PING) => {
                    ws::write_frame(&mut stream, ws::OP_PONG, &recv_buf)?;
                }
                Some(ws::OP_BINARY) if !recv_buf.is_empty() => match recv_buf[0] {
                    0x02 if recv_buf.len() >= 9 => {
                        ws::write_frame(&mut stream, ws::OP_BINARY, &recv_buf[..9])?;
                    }
                    0x03 if recv_buf.len() >= 3 => {
                        let cmd = recv_buf[1];
                        let arg = recv_buf[2];
                        if cmd == 1 {
                            let pad = arg == 2;
                            state.pad_only.store(pad, Ordering::Relaxed);
                            if !pad {
                                need_idr = true;
                            }
                        } else if cmd == 2 {
                            state.paused.store(true, Ordering::Relaxed);
                        } else if cmd == 3 {
                            state.paused.store(false, Ordering::Relaxed);
                            need_idr = true;
                        } else if cmd == 4 {
                            // Quality preset: store for next capture restart
                            println!("quality preset requested: {}", arg);
                        } else if cmd == 5 && recv_buf.len() >= 4 {
                            // Scroll: dx and dy are in recv_buf[2] and recv_buf[3]
                            let dx = recv_buf[2] as i8 as i32;
                            let dy = recv_buf[3] as i8 as i32;
                            println!("scroll received: dx={} dy={}", dx, dy);
                            if let Some(dev) = state.stylus.lock().unwrap().as_mut() {
                                let _ = dev.scroll(dx, dy);
                            }
                        }
                    }
                    0x30 if recv_buf.len() >= 1 + InputEvent::LEN => {
                        if let Ok(ev) = InputEvent::decode(&recv_buf[1..1 + InputEvent::LEN]) {
                            if let Some(dev) = state.stylus.lock().unwrap().as_mut() {
                                let _ = dev.inject(&ev);
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        if state.paused.load(Ordering::Relaxed) || state.pad_only.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(8));
            continue;
        }

        // 2) Pick next packet without holding the lock across socket writes.
        let pkt_opt = {
            let st = state.stream.lock().unwrap();
            if let Some(idr) = st.last_idr.as_ref().filter(|_| need_idr) {
                need_idr = false;
                last_seq = Some(idr.seq);
                Some(idr.clone())
            } else if let Some(prev) = last_seq {
                let oldest = st.ring.front().map(|p| p.seq);
                if let Some(o) = oldest {
                    if prev + 1 < o {
                        // Fell behind ring window: jump straight to latest IDR.
                        if let Some(idr) = st.last_idr.as_ref() {
                            last_seq = Some(idr.seq);
                            Some(idr.clone())
                        } else {
                            None
                        }
                    } else {
                        let next = st.ring.iter().find(|p| p.seq > prev).cloned();
                        if let Some(ref p) = next {
                            last_seq = Some(p.seq);
                        }
                        next
                    }
                } else {
                    st.last_jpeg.as_ref().filter(|j| j.seq > prev).cloned().inspect(|p| {
                        last_seq = Some(p.seq);
                    })
                }
            } else if let Some(j) = st.last_jpeg.as_ref() {
                last_seq = Some(j.seq);
                Some(j.clone())
            } else {
                None
            }
        };

        if let Some(pkt) = pkt_opt {
            send_buf.clear();
            match pkt.kind {
                KIND_H264_IDR | KIND_H264_P => {
                    send_buf.push(0x10);
                    send_buf.push(pkt.kind); // 1 = keyframe, 0 = delta
                }
                _ => {
                    send_buf.push(0x01); // JPEG
                }
            }
            send_buf.extend_from_slice(&pkt.data);
            ws::write_frame(&mut stream, ws::OP_BINARY, &send_buf)?;
            last_send = Instant::now();
        } else if last_send.elapsed() > Duration::from_millis(8) {
            thread::sleep(Duration::from_millis(1));
        }
    }
}
