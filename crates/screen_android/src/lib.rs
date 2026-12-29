//! Android NDK client core for `screen_go`.
//!
//! Runs on the tablet. Opens the WebSocket connection to `screen_host web`,
//! reads binary frames, and exposes them to Kotlin through JNI. Kotlin feeds
//! H.264 frames to Android's built-in MediaCodec (no GApps, no browser
//! WebCodecs needed). Touch/stylus input is encoded with `screen_proto` and
//! sent back to the host.
//!
//! Wire tags (server -> client):
//!   0x10: H.264 (byte 1 = 1 keyframe, 0 delta), payload starts at byte 2
//!   0x01: JPEG (payload starts at byte 1)
//!   0x02: ping/pong (8-byte timestamp)

use jni::objects::JClass;
use jni::sys::{jbyteArray, jint, jlong};
use jni::JNIEnv;
use screen_proto::input::{InputEvent, TouchAction};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;

struct Client {
    stream: TcpStream,
}

static NEXT_HANDLE: Mutex<i64> = Mutex::new(1);
static HANDLES: Mutex<Vec<(i64, Client)>> = Mutex::new(Vec::new());

const WS_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn client_index(handle: i64) -> Option<usize> {
    let list = HANDLES.lock().unwrap();
    list.iter().position(|(h, _)| *h == handle)
}

fn ws_handshake(stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {WS_KEY}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut head = Vec::with_capacity(512);
    let mut b = [0u8; 1];
    loop {
        stream.read_exact(&mut b)?;
        head.push(b[0]);
        if head.len() >= 4 && &head[head.len() - 4..] == b"\r\n\r\n" {
            break;
        }
        if head.len() > 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "handshake too big"));
        }
    }
    let text = String::from_utf8_lossy(&head);
    if !text.starts_with("HTTP/1.1 101") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ws upgrade rejected"));
    }
    Ok(())
}

fn read_ws_frame(stream: &mut TcpStream, out: &mut Vec<u8>) -> io::Result<u8> {
    let mut h = [0u8; 2];
    stream.read_exact(&mut h)?;
    let opcode = h[0] & 0x0F;
    let masked = (h[1] & 0x80) != 0;
    let mut len = (h[1] & 0x7F) as u64;
    if len == 126 {
        let mut e = [0u8; 2];
        stream.read_exact(&mut e)?;
        len = u16::from_be_bytes(e) as u64;
    } else if len == 127 {
        let mut e = [0u8; 8];
        stream.read_exact(&mut e)?;
        len = u64::from_be_bytes(e);
    }
    if len > 16 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ws frame too large"));
    }
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask)?;
    }
    out.resize(len as usize, 0);
    if len > 0 {
        stream.read_exact(&mut out[..len as usize])?;
        if masked {
            for (i, byte) in out.iter_mut().enumerate() {
                *byte ^= mask[i & 3];
            }
        }
    }
    Ok(opcode)
}

fn write_ws_binary(stream: &mut TcpStream, payload: &[u8]) -> io::Result<()> {
    let len = payload.len();
    let mut header = Vec::with_capacity(14);
    header.push(0x82);
    if len < 126 {
        header.push(0x80 | len as u8);
    } else if len <= u16::MAX as usize {
        header.push(0x80 | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(0x80 | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = [0x5Au8, 0xA5, 0x3C, 0xC3];
    header.extend_from_slice(&mask);
    let mut body = Vec::with_capacity(len);
    for (i, b) in payload.iter().enumerate() {
        body.push(b ^ mask[i & 3]);
    }
    stream.write_all(&header)?;
    stream.write_all(&body)?;
    stream.flush()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeConnect(
    mut env: JNIEnv,
    _class: JClass,
    host: jni::objects::JString,
    port: jint,
) -> jlong {
    let host: String = match env.get_string(&host) {
        Ok(s) => s.into(),
        Err(_) => return 0,
    };
    let port = port as u16;
    let mut stream = match TcpStream::connect((host.as_str(), port)) {
        Ok(s) => s,
        Err(_) => return 0,
    };
    let _ = stream.set_nodelay(true);
    if ws_handshake(&mut stream, &host, port).is_err() {
        return 0;
    }
    let handle = {
        let mut n = NEXT_HANDLE.lock().unwrap();
        let h = *n;
        *n += 1;
        h
    };
    HANDLES.lock().unwrap().push((handle, Client { stream }));
    handle
}

/// Read the next binary frame from the host. Returns a Java byte array with the
/// wire tag at index 0, or null when the stream closes.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeReadFrame(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jbyteArray {
    let idx = match client_index(handle) {
        Some(i) => i,
        None => return std::ptr::null_mut(),
    };
    let mut payload = Vec::with_capacity(256 * 1024);
    let mut list = HANDLES.lock().unwrap();
    let (_, client) = &mut list[idx];
    loop {
        payload.clear();
        let opcode = match read_ws_frame(&mut client.stream, &mut payload) {
            Ok(op) => op,
            Err(_) => return std::ptr::null_mut(),
        };
        if opcode == 0x02 {
            break;
        }
        if opcode == 0x08 {
            return std::ptr::null_mut();
        }
    }
    let arr = match env.new_byte_array(payload.len() as i32) {
        Ok(a) => a,
        Err(_) => return std::ptr::null_mut(),
    };
    if !payload.is_empty() {
        let signed: Vec<i8> = payload.iter().map(|&b| b as i8).collect();
        let _ = env.set_byte_array_region(&arr, 0, &signed);
    }
    arr.into_raw()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeSendInput(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    pointer_id: jint,
    action: jint,
    tool: jint,
    flags: jint,
    x: jint,
    y: jint,
    pressure: jint,
    dt_us: jint,
) -> jint {
    let idx = match client_index(handle) {
        Some(i) => i,
        None => return -1,
    };
    let mut list = HANDLES.lock().unwrap();
    let (_, client) = &mut list[idx];
    let action = match TouchAction::from_u8(action as u8) {
        Ok(a) => a,
        Err(_) => return -1,
    };
    let ev = InputEvent {
        pointer_id: pointer_id as u8,
        action,
        tool: tool as u8,
        flags: flags as u8,
        x: x as u16,
        y: y as u16,
        pressure: pressure as u16,
        dt_us: dt_us as u16,
    };
    let mut packet = [0u8; 1 + InputEvent::LEN];
    packet[0] = 0x30;
    let mut body = [0u8; InputEvent::LEN];
    ev.encode(&mut body);
    packet[1..].copy_from_slice(&body);
    match write_ws_binary(&mut client.stream, &packet) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeSendScroll(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    dx: jint,
    dy: jint,
) -> jint {
    let idx = match client_index(handle) {
        Some(i) => i,
        None => return -1,
    };
    let mut list = HANDLES.lock().unwrap();
    let (_, client) = &mut list[idx];
    // Send as a control packet: cmd=5, arg=0, value encodes dx/dy
    // dx and dy are small scroll deltas (clamped to i16)
    let dx_clamped = dx.clamp(-127, 127) as i8 as u8;
    let dy_clamped = dy.clamp(-127, 127) as i8 as u8;
    let packet = [0x03u8, 5u8, dx_clamped, dy_clamped];
    match write_ws_binary(&mut client.stream, &packet) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeSendControl(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    cmd: jint,
    arg: jint,
) -> jint {
    let idx = match client_index(handle) {
        Some(i) => i,
        None => return -1,
    };
    let mut list = HANDLES.lock().unwrap();
    let (_, client) = &mut list[idx];
    let packet = [0x03u8, cmd as u8, arg as u8];
    match write_ws_binary(&mut client.stream, &packet) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeSendPing(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    ts_low: jint,
    ts_high: jint,
) -> jint {
    let idx = match client_index(handle) {
        Some(i) => i,
        None => return -1,
    };
    let mut list = HANDLES.lock().unwrap();
    let (_, client) = &mut list[idx];
    let ts = ((ts_high as u32 as u64) << 32) | (ts_low as u32 as u64);
    let mut packet = [0u8; 9];
    packet[0] = 0x02;
    packet[1..9].copy_from_slice(&ts.to_le_bytes());
    match write_ws_binary(&mut client.stream, &packet) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_screengo_NativeBridge_nativeClose(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let mut list = HANDLES.lock().unwrap();
    list.retain(|(h, _)| *h != handle);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_key_len() {
        assert_eq!(WS_KEY.len(), 24);
    }
}
