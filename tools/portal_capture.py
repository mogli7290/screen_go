#!/usr/bin/env python3
"""Low-latency Wayland screen capture bridge for screen_go.

Modes:
  --mode wlr    : Persistent native C wlr-screencopy daemon (fast, single monitor, zero crashes)
  --mode mirror : xdg-desktop-portal ScreenCast (PipeWire SHM) -> auto-fallback to wlr/grim
  --mode grim   : Direct wlr-screencopy via `grim` fallback
  --mode extend : GNOME Mutter CreateVirtualMonitor (not available on niri)
  --mode test   : GStreamer videotestsrc (no portal dialog, instant USB test)

Codecs:
  --codec h264  : Zero-latency libx264 (ultrafast, baseline, 0 B-frames) -> WebCodecs HW decode
  --codec jpeg  : Intel QuickSync qsvjpegenc (fallback: jpegenc idct-method=ifast / grim jpeg)

Wire format to stdout:
  [u32 LE payload_len][u8 kind][payload bytes]
  kind: 0 = H.264 P-frame, 1 = H.264 IDR keyframe (with SPS+PPS), 2 = JPEG frame
"""

import argparse
import faulthandler
import os
import select
import shutil
import struct
import subprocess
import sys
import time
import gi

faulthandler.enable()

gi.require_version("Gio", "2.0")
gi.require_version("Gst", "1.0")
gi.require_version("GstApp", "1.0")
from gi.repository import Gio, GLib, Gst, GstApp  # noqa: E402

TOKEN_PATH = os.path.expanduser("~/.config/screen_go/restore_token")
KIND_H264_P = 0
KIND_H264_IDR = 1
KIND_JPEG = 2


def log(msg: str) -> None:
    print(f"[capture] {msg}", file=sys.stderr, flush=True)


def load_token() -> str | None:
    try:
        with open(TOKEN_PATH, "r", encoding="utf-8") as f:
            t = f.read().strip()
            return t or None
    except OSError:
        return None


def save_token(token: str) -> None:
    try:
        os.makedirs(os.path.dirname(TOKEN_PATH), exist_ok=True)
        with open(TOKEN_PATH, "w", encoding="utf-8") as f:
            f.write(token)
    except OSError as e:
        log(f"could not save restore_token: {e}")


def is_h264_idr(buf: bytes) -> bool:
    i, n = 0, len(buf)
    while i + 3 < n:
        if buf[i] == 0 and buf[i + 1] == 0:
            if buf[i + 2] == 1:
                if (buf[i + 3] & 0x1F) == 5:
                    return True
                i += 4
                continue
            if i + 4 < n and buf[i + 2] == 0 and buf[i + 3] == 1:
                if (buf[i + 4] & 0x1F) == 5:
                    return True
                i += 5
                continue
        i += 1
    return False


def write_packet(out_fd, kind: int, data: bytes) -> None:
    out_fd.write(struct.pack("<IB", len(data), kind))
    out_fd.write(data)
    out_fd.flush()


def spawn_x264(width: int, height: int, fps: int, crf: int, pix_fmt: str = "yuv420p") -> subprocess.Popen:
    cmd = [
        "ffmpeg",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt,
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "pipe:0",
    ]
    if pix_fmt != "yuv420p":
        cmd += ["-vf", "format=yuv420p"]
    cmd += [
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-tune",
        "zerolatency",
        "-profile:v",
        "main",
        "-level",
        "4.0",
        "-threads",
        "2",
        "-bf",
        "0",
        "-g",
        "60",
        "-x264-params",
        "repeat-headers=1:scenecut=0:rc-lookahead=0:sync-lookahead=0:slices=1",
        "-crf",
        str(crf),
        "-maxrate",
        "20M",
        "-bufsize",
        "4M",
        "-flush_packets",
        "1",
        "-f",
        "h264",
        "pipe:1",
    ]
    return subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)


def read_x264_au(proc: subprocess.Popen, first_frame: bool) -> bytes:
    stdout_fd = proc.stdout.fileno()
    chunks = []
    deadline = time.monotonic() + (0.6 if first_frame else 0.08)
    while time.monotonic() < deadline:
        timeout = 0.005 if chunks else 0.015
        ready, _, _ = select.select([stdout_fd], [], [], timeout)
        if ready:
            data = os.read(stdout_fd, 262144)
            if not data:
                break
            chunks.append(data)
        elif chunks:
            break
    return b"".join(chunks)


def parse_ppm(buf: bytes) -> tuple[int, int, bytes] | None:
    """Parse binary P6 PPM image into (width, height, rgb24_bytes)."""
    if not buf.startswith(b"P6"):
        return None
    i = 2
    n = len(buf)
    tokens: list[bytes] = []
    while len(tokens) < 3 and i < n:
        # Skip whitespace and comments
        while i < n and buf[i] in b" \t\r\n":
            i += 1
        if i < n and buf[i] == ord("#"):
            while i < n and buf[i] != ord("\n"):
                i += 1
            continue
        start = i
        while i < n and buf[i] not in b" \t\r\n#":
            i += 1
        if i > start:
            tokens.append(buf[start:i])
    if len(tokens) < 3 or i >= n:
        return None
    # Exactly one whitespace byte separates maxval from raw RGB pixels.
    i += 1
    w = int(tokens[0])
    h = int(tokens[1])
    expected = w * h * 3
    if len(buf) - i < expected:
        return None
    return w, h, buf[i : i + expected]


def find_wlr_capture() -> str | None:
    for c in ("target/release/wlr_capture", "../target/release/wlr_capture"):
        if os.path.isfile(c) and os.access(c, os.X_OK):
            return c
    return shutil.which("wlr_capture")


def run_wlr_capture(width: int, height: int, fps: int, quality: int, codec: str, output: str | None = None) -> bool:
    """Zero-subprocess persistent wlr-screencopy -> direct pipe to ffmpeg (0 Python pixel copies)."""
    bin_path = find_wlr_capture()
    if not bin_path:
        log("wlr_capture binary not found, falling back to grim")
        return run_grim_capture(width, height, fps, quality, codec)

    wlr_cmd = [bin_path, "--fps", str(fps)]
    if output:
        wlr_cmd += ["--output", output]
    wlr = subprocess.Popen(wlr_cmd, stdout=subprocess.PIPE, stderr=sys.stderr, bufsize=0)
    try:
        hdr_line = wlr.stdout.readline().decode("ascii", errors="replace").strip()
        if not hdr_line:
            log("wlr_capture exited before sending stream header")
            return False
        parts = hdr_line.split()
        src_w, src_h, stride = int(parts[0]), int(parts[1]), int(parts[2])
        pix_fmt = parts[3]
        raw_w = stride // 4
        if raw_w < src_w:
            log(f"unexpected stride={stride} for width={src_w}")
            return False

        # Build fast filter chain: crop padding if any -> fast_bilinear downscale -> yuv420p.
        filters = []
        if raw_w != src_w:
            filters.append(f"crop={src_w}:{src_h}:0:0")
        target_w = min(width, src_w) & ~1
        if target_w < src_w:
            filters.append(f"scale={target_w}:-2:flags=bicubic")
        elif (src_w & 1) or (src_h & 1):
            filters.append("scale=trunc(iw/2)*2:trunc(ih/2)*2")
        filters.append("format=nv12" if codec == "jpeg" else "format=yuv420p")
        vf = ",".join(filters)

        if codec == "jpeg":
            qv = max(2, min(31, int(round(31 - (quality * 0.25)))))
            ff_cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error",
                "-f", "rawvideo", "-pix_fmt", pix_fmt,
                "-s", f"{raw_w}x{src_h}", "-r", str(fps), "-i", "pipe:0",
                "-vf", vf,
                "-c:v", "mjpeg", "-q:v", str(qv),
                "-flush_packets", "1", "-f", "mjpeg", "pipe:1",
            ]
        else:
            crf = max(12, min(24, int(round(24 - (quality * 0.12)))))
            ff_cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error",
                "-f", "rawvideo", "-pix_fmt", pix_fmt,
                "-s", f"{raw_w}x{src_h}", "-r", str(fps), "-i", "pipe:0",
                "-vf", vf,
                "-c:v", "libx264", "-preset", "veryfast", "-tune", "zerolatency",
                "-profile:v", "main", "-level", "4.0",
                "-threads", "2", "-bf", "0", "-g", "15",
                "-x264-params", "repeat-headers=1:scenecut=1:rc-lookahead=0:sync-lookahead=0:slices=1",
                "-crf", str(crf), "-maxrate", "20M", "-bufsize", "4M",
                "-flush_packets", "1", "-f", "h264", "pipe:1",
            ]

        log(f"wlr ({codec}): {src_w}x{src_h} ({pix_fmt}) -> {vf}")
        # Pipe wlr_capture stdout DIRECTLY to ffmpeg stdin (zero Python pixel copy!).
        enc = subprocess.Popen(
            ff_cmd, stdin=wlr.stdout, stdout=subprocess.PIPE, stderr=sys.stderr, bufsize=0
        )
        # Allow wlr_capture to receive SIGPIPE if ffmpeg exits.
        wlr.stdout.close()

        out_fd = sys.stdout.buffer
        enc_fd = enc.stdout.fileno()
        got_any = False
        stat_t0 = time.monotonic()
        stat_frames = 0
        stat_bytes = 0

        if codec == "jpeg":
            buf = bytearray()
            while True:
                chunk = os.read(enc_fd, 65536)
                if not chunk:
                    break
                buf.extend(chunk)
                while True:
                    soi = buf.find(b"\xff\xd8")
                    if soi < 0:
                        buf.clear()
                        break
                    eoi = buf.find(b"\xff\xd9", soi + 2)
                    if eoi < 0:
                        if soi > 0:
                            del buf[:soi]
                        break
                    frame = bytes(buf[soi : eoi + 2])
                    del buf[: eoi + 2]
                    write_packet(out_fd, KIND_JPEG, frame)
                    got_any = True
                    stat_frames += 1
                    stat_bytes += len(frame)
                    now = time.monotonic()
                    if now - stat_t0 >= 2.0 and stat_frames > 0:
                        dt = now - stat_t0
                        mbps = (stat_bytes * 8) / (dt * 1_000_000)
                        avg_kb = (stat_bytes / stat_frames) / 1024.0
                        log(f"wlr jpeg: {stat_frames / dt:.1f} fps | {avg_kb:.1f} KB/frame | {mbps:.2f} Mbps")
                        stat_t0 = now
                        stat_frames = 0
                        stat_bytes = 0
        else:
            # Read complete Access Units directly from ffmpeg H.264 stream (low-latency drain).
            pending = bytearray()
            while True:
                r, _, _ = select.select([enc_fd], [], [], 0.05)
                if r:
                    chunk = os.read(enc_fd, 262144)
                    if not chunk:
                        break
                    pending.extend(chunk)
                    # Drain any immediately buffered bytes of the same frame.
                    while True:
                        r2, _, _ = select.select([enc_fd], [], [], 0.001)
                        if not r2:
                            break
                        more = os.read(enc_fd, 262144)
                        if not more:
                            break
                        pending.extend(more)
                    au = bytes(pending)
                    pending.clear()
                    kind = KIND_H264_IDR if is_h264_idr(au) else KIND_H264_P
                    write_packet(out_fd, kind, au)
                    got_any = True
                    stat_frames += 1
                    stat_bytes += len(au)

                now = time.monotonic()
                if now - stat_t0 >= 2.0 and stat_frames > 0:
                    dt = now - stat_t0
                    mbps = (stat_bytes * 8) / (dt * 1_000_000)
                    avg_kb = (stat_bytes / stat_frames) / 1024.0
                    log(f"wlr h264: {stat_frames / dt:.1f} fps | {avg_kb:.1f} KB/frame | {mbps:.2f} Mbps")
                    stat_t0 = now
                    stat_frames = 0
                    stat_bytes = 0

        enc.terminate()
        try:
            enc.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            enc.kill()
        return got_any
    except (BrokenPipeError, KeyboardInterrupt):
        return True
    finally:
        wlr.terminate()
        try:
            wlr.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            wlr.kill()


def run_grim_capture(width: int, height: int, fps: int, quality: int, codec: str) -> bool:
    """Zero-crash wlr-screencopy capture via `grim` (works reliably on niri)."""
    if not shutil.which("grim"):
        log("grim not found")
        return False

    out_fd = sys.stdout.buffer
    # Keep even dimensions and reasonable scale for a 2-core i7-6600U.
    scale = max(0.3, min(1.0, width / 1920.0))
    log(f"grim ({codec}) starting: scale={scale:.3f}, target_fps={fps}")

    enc = None
    enc_w = 0
    enc_h = 0
    crf = max(12, min(24, int(round(24 - (quality * 0.12)))))
    min_interval = 1.0 / max(1, fps)
    stat_t0 = time.monotonic()
    stat_frames = 0
    stat_bytes = 0
    first_frame = True
    got_any = False

    try:
        while True:
            t0 = time.monotonic()
            if codec == "jpeg":
                res = subprocess.run(
                    ["grim", "-c", "-s", f"{scale:.3f}", "-t", "jpeg", "-q", str(quality), "-"],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                )
                if res.returncode != 0 or not res.stdout:
                    log(f"grim jpeg exited with rc={res.returncode}")
                    return got_any
                write_packet(out_fd, KIND_JPEG, res.stdout)
                got_any = True
                stat_frames += 1
                stat_bytes += len(res.stdout)
            else:
                res = subprocess.run(
                    ["grim", "-c", "-s", f"{scale:.3f}", "-t", "ppm", "-"],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                )
                if res.returncode != 0 or not res.stdout:
                    log(f"grim ppm exited with rc={res.returncode}")
                    return got_any
                parsed = parse_ppm(res.stdout)
                if parsed is None:
                    log("grim returned invalid PPM frame")
                    continue
                w, h, rgb = parsed
                # libx264 yuv420p requires even width/height.
                ew, eh = w & ~1, h & ~1
                if ew != w or eh != h:
                    # Trim odd bottom row or right pixel cleanly.
                    trimmed = bytearray(ew * eh * 3)
                    row_in = w * 3
                    row_out = ew * 3
                    for r in range(eh):
                        trimmed[r * row_out : (r + 1) * row_out] = rgb[r * row_in : r * row_in + row_out]
                    rgb = bytes(trimmed)
                if enc is None or ew != enc_w or eh != enc_h:
                    if enc is not None:
                        try:
                            enc.stdin.close()
                        except OSError:
                            pass
                        enc.terminate()
                        enc.wait(timeout=1.0)
                    enc_w, enc_h = ew, eh
                    first_frame = True
                    log(f"grim h264 encoder started: {enc_w}x{enc_h} crf={crf}")
                    enc = spawn_x264(enc_w, enc_h, fps, crf, pix_fmt="rgb24")

                enc.stdin.write(rgb)
                enc.stdin.flush()
                au = read_x264_au(enc, first_frame)
                first_frame = False
                if au:
                    kind = KIND_H264_IDR if is_h264_idr(au) else KIND_H264_P
                    write_packet(out_fd, kind, au)
                    got_any = True
                    stat_frames += 1
                    stat_bytes += len(au)

            now = time.monotonic()
            if now - stat_t0 >= 2.0 and stat_frames > 0:
                dt = now - stat_t0
                mbps = (stat_bytes * 8) / (dt * 1_000_000)
                avg_kb = (stat_bytes / stat_frames) / 1024.0
                log(f"grim {codec}: {stat_frames / dt:.1f} fps | {avg_kb:.1f} KB/frame | {mbps:.2f} Mbps")
                stat_t0 = now
                stat_frames = 0
                stat_bytes = 0

            elapsed = time.monotonic() - t0
            if elapsed < min_interval:
                time.sleep(min_interval - elapsed)
    except (BrokenPipeError, KeyboardInterrupt):
        return True
    finally:
        if enc is not None:
            try:
                enc.stdin.close()
            except OSError:
                pass
            enc.terminate()
            try:
                enc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                enc.kill()
    return got_any


def run_gst_h264(pipeline_str: str, width: int, height: int, fps: int, crf: int) -> bool:
    Gst.init(None)
    log(f"pipeline (h264): {pipeline_str}")
    pipeline = Gst.parse_launch(pipeline_str)
    appsink = pipeline.get_by_name("out")
    out_fd = sys.stdout.buffer

    enc = spawn_x264(width, height, fps, crf)
    pipeline.set_state(Gst.State.PLAYING)
    bus = pipeline.get_bus()

    got_any = False
    first_frame = True
    stat_t0 = time.monotonic()
    last_emit = 0.0
    min_interval = 1.0 / max(1, fps)
    stat_frames = 0
    stat_bytes = 0
    expected_size = width * height * 3 // 2

    try:
        while True:
            sample = appsink.try_pull_sample(Gst.SECOND // 4)
            if sample is not None:
                now = time.monotonic()
                if not first_frame and (now - last_emit) < min_interval * 0.85:
                    pass
                else:
                    buf = sample.get_buffer()
                    ok, mapinfo = buf.map(Gst.MapFlags.READ)
                    if ok:
                        raw_len = len(mapinfo.data)
                        if raw_len == expected_size:
                            try:
                                enc.stdin.write(mapinfo.data)
                                enc.stdin.flush()
                            finally:
                                buf.unmap(mapinfo)

                            au = read_x264_au(enc, first_frame)
                            first_frame = False
                            last_emit = now
                            if au:
                                kind = KIND_H264_IDR if is_h264_idr(au) else KIND_H264_P
                                write_packet(out_fd, kind, au)
                                got_any = True
                                stat_frames += 1
                                stat_bytes += len(au)
                        else:
                            buf.unmap(mapinfo)
                            log(f"unexpected I420 frame size: {raw_len} != {expected_size}")

            now = time.monotonic()
            if now - stat_t0 >= 2.0 and stat_frames > 0:
                dt = now - stat_t0
                mbps = (stat_bytes * 8) / (dt * 1_000_000)
                avg_kb = (stat_bytes / stat_frames) / 1024.0
                log(f"h264: {stat_frames / dt:.1f} fps | {avg_kb:.1f} KB/frame | {mbps:.2f} Mbps")
                stat_t0 = now
                stat_frames = 0
                stat_bytes = 0

            msg = bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
            if msg is not None:
                if msg.type == Gst.MessageType.ERROR:
                    err, dbg = msg.parse_error()
                    log(f"gst error: {err} ({dbg})")
                elif msg.type == Gst.MessageType.EOS:
                    log("gst EOS")
                break
    except (BrokenPipeError, KeyboardInterrupt):
        return True
    finally:
        pipeline.set_state(Gst.State.NULL)
        try:
            enc.stdin.close()
        except OSError:
            pass
        enc.terminate()
        try:
            enc.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            enc.kill()
        log(f"h264 pipeline stopped (got_any={got_any}, ffmpeg_rc={enc.returncode})")
    return got_any


def run_gst_jpeg(pipeline_str: str) -> bool:
    Gst.init(None)
    log(f"pipeline (jpeg): {pipeline_str}")
    pipeline = Gst.parse_launch(pipeline_str)
    appsink = pipeline.get_by_name("out")
    out_fd = sys.stdout.buffer

    pipeline.set_state(Gst.State.PLAYING)
    bus = pipeline.get_bus()
    got_any = False
    stat_t0 = time.monotonic()
    stat_frames = 0
    stat_bytes = 0

    try:
        while True:
            sample = appsink.try_pull_sample(Gst.SECOND // 4)
            if sample is not None:
                buf = sample.get_buffer()
                ok, mapinfo = buf.map(Gst.MapFlags.READ)
                if ok:
                    data = mapinfo.data
                    write_packet(out_fd, KIND_JPEG, data)
                    stat_frames += 1
                    stat_bytes += len(data)
                    buf.unmap(mapinfo)
                    got_any = True

            now = time.monotonic()
            if now - stat_t0 >= 2.0 and stat_frames > 0:
                dt = now - stat_t0
                mbps = (stat_bytes * 8) / (dt * 1_000_000)
                avg_kb = (stat_bytes / stat_frames) / 1024.0
                log(f"jpeg: {stat_frames / dt:.1f} fps | {avg_kb:.1f} KB/frame | {mbps:.2f} Mbps")
                stat_t0 = now
                stat_frames = 0
                stat_bytes = 0

            msg = bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
            if msg is not None:
                if msg.type == Gst.MessageType.ERROR:
                    err, dbg = msg.parse_error()
                    log(f"gst error: {err} ({dbg})")
                elif msg.type == Gst.MessageType.EOS:
                    log("gst EOS")
                break
    except (BrokenPipeError, KeyboardInterrupt):
        return True
    finally:
        pipeline.set_state(Gst.State.NULL)
    return got_any


def build_source(is_pipewire: bool, node_id: int | None, pw_fd: int | None) -> tuple[str, int | None]:
    if not is_pipewire:
        return "videotestsrc is-live=true pattern=smpte", None
    if pw_fd is not None:
        dup_fd = os.dup(pw_fd)
        os.set_inheritable(dup_fd, True)
        # Never use libgstgl (crashes on Fedora 44 + niri XR24 DMABuf).
        return (
            f"pipewiresrc fd={dup_fd} path={node_id} do-timestamp=true keepalive-time=100",
            dup_fd,
        )
    return (
        f"pipewiresrc path={node_id} do-timestamp=true keepalive-time=100",
        None,
    )


def run_capture(
    is_pipewire: bool,
    node_id: int | None,
    pw_fd: int | None,
    width: int,
    height: int,
    fps: int,
    quality: int,
    codec: str,
) -> None:
    src, dup_fd = build_source(is_pipewire, node_id, pw_fd)
    ok = False
    try:
        if codec == "h264":
            crf = max(12, min(24, int(round(24 - (quality * 0.12)))))
            pipe = (
                f"{src} ! video/x-raw "
                f"! queue max-size-buffers=1 leaky=downstream "
                f"! videoconvert ! videoscale add-borders=true "
                f"! video/x-raw,format=I420,width={width},height={height} "
                f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
            )
            ok = run_gst_h264(pipe, width, height, fps, crf)
        else:
            pipe_qsv = (
                f"{src} ! video/x-raw "
                f"! queue max-size-buffers=1 leaky=downstream "
                f"! videoconvert ! videoscale add-borders=true "
                f"! video/x-raw,format=NV12,width={width},height={height} "
                f"! qsvjpegenc quality={quality} "
                f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
            )
            ok = run_gst_jpeg(pipe_qsv)
            if not ok:
                pipe_sw = (
                    f"{src} ! video/x-raw "
                    f"! queue max-size-buffers=1 leaky=downstream "
                    f"! videoconvert ! videoscale add-borders=true "
                    f"! video/x-raw,format=I420,width={width},height={height} "
                    f"! jpegenc quality={quality} idct-method=ifast "
                    f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
                )
                ok = run_gst_jpeg(pipe_sw)
    finally:
        if dup_fd is not None:
            try:
                os.close(dup_fd)
            except OSError:
                pass

    if not ok and is_pipewire:
        log("PipeWire SHM unavailable on this compositor; falling back to wlr_capture...")
        output = None
        run_wlr_capture(width, height, fps, quality, codec, output)


def portal_mirror(width: int, height: int, fps: int, quality: int, codec: str) -> None:
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    sender = bus.get_unique_name()[1:].replace(".", "_")
    loop = GLib.MainLoop()
    token_counter = 0

    def next_token() -> str:
        nonlocal token_counter
        token_counter += 1
        return f"sg_{os.getpid()}_{token_counter}"

    def call_and_wait(method: str, args: GLib.Variant, expected_tok: str) -> dict:
        resp_box = {"code": 2, "results": {}}
        path = f"/org/freedesktop/portal/desktop/request/{sender}/{expected_tok}"

        def on_response(_conn, _sender, _obj, _iface, _sig, params):
            code, results = params.unpack()
            resp_box["code"] = code
            resp_box["results"] = results
            loop.quit()

        sub = bus.signal_subscribe(
            "org.freedesktop.portal.Desktop",
            "org.freedesktop.portal.Request",
            "Response",
            path,
            None,
            Gio.DBusSignalFlags.NONE,
            on_response,
        )
        try:
            bus.call_sync(
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.ScreenCast",
                method,
                args,
                None,
                Gio.DBusCallFlags.NONE,
                -1,
                None,
            )
            loop.run()
        finally:
            bus.signal_unsubscribe(sub)
        if resp_box["code"] != 0:
            raise RuntimeError(f"{method} rejected/failed (code={resp_box['code']})")
        return resp_box["results"]

    t1 = next_token()
    s_res = call_and_wait(
        "CreateSession",
        GLib.Variant(
            "(a{sv})",
            (
                {
                    "handle_token": GLib.Variant("s", t1),
                    "session_handle_token": GLib.Variant("s", f"sg_sess_{os.getpid()}"),
                },
            ),
        ),
        t1,
    )
    session = s_res["session_handle"]

    opts = {
        "handle_token": GLib.Variant("s", next_token()),
        "types": GLib.Variant("u", 1),
        "multiple": GLib.Variant("b", False),
        "cursor_mode": GLib.Variant("u", 2),
        "persist_mode": GLib.Variant("u", 2),
    }
    saved = load_token()
    if saved:
        opts["restore_token"] = GLib.Variant("s", saved)

    t2 = opts["handle_token"].get_string()
    call_and_wait("SelectSources", GLib.Variant("(oa{sv})", (session, opts)), t2)

    t3 = next_token()
    start_res = call_and_wait(
        "Start",
        GLib.Variant("(osa{sv})", (session, "", {"handle_token": GLib.Variant("s", t3)})),
        t3,
    )
    if "restore_token" in start_res and start_res["restore_token"]:
        save_token(start_res["restore_token"])

    streams = start_res.get("streams", [])
    if not streams:
        raise RuntimeError("no streams returned by ScreenCast portal")
    node_id = streams[0][0]

    msg, fd_list = bus.call_with_unix_fd_list_sync(
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.ScreenCast",
        "OpenPipeWireRemote",
        GLib.Variant("(oa{sv})", (session, {})),
        GLib.VariantType("(h)"),
        Gio.DBusCallFlags.NONE,
        -1,
        None,
        None,
    )
    pw_fd = fd_list.get(msg.unpack()[0])
    os.set_inheritable(pw_fd, True)
    log(f"portal stream ready: node_id={node_id} fd={pw_fd} codec={codec}")

    run_capture(True, node_id, pw_fd, width, height, fps, quality, codec)


def mutter_extend(width: int, height: int, fps: int, quality: int, codec: str) -> None:
    if os.environ.get("NIRI_SOCKET"):
        log(
            "niri does not expose org.gnome.Mutter.ScreenCast (RecordVirtual). "
            "Use --mode grim or --mode mirror on niri (or a dummy HDMI plug for true extended display)."
        )
        sys.exit(2)

    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    loop = GLib.MainLoop()

    res = bus.call_sync(
        "org.gnome.Mutter.ScreenCast",
        "/org/gnome/Mutter/ScreenCast",
        "org.gnome.Mutter.ScreenCast",
        "CreateSession",
        GLib.Variant("(a{sv})", ({},)),
        GLib.VariantType("(o)"),
        Gio.DBusCallFlags.NONE,
        -1,
        None,
    )
    session_path = res.unpack()[0]

    stream_res = bus.call_sync(
        "org.gnome.Mutter.ScreenCast",
        session_path,
        "org.gnome.Mutter.ScreenCast.Session",
        "RecordVirtual",
        GLib.Variant("(a{sv})", ({"cursor-mode": GLib.Variant("u", 1)},)),
        GLib.VariantType("(o)"),
        Gio.DBusCallFlags.NONE,
        -1,
        None,
    )
    stream_path = stream_res.unpack()[0]

    node_box = {"node_id": None}

    def on_added(_conn, _sender, _obj, _iface, _sig, params):
        node_box["node_id"] = params.unpack()[0]
        loop.quit()

    sub = bus.signal_subscribe(
        "org.gnome.Mutter.ScreenCast",
        "org.gnome.Mutter.ScreenCast.Stream",
        "PipeWireStreamAdded",
        stream_path,
        None,
        Gio.DBusSignalFlags.NONE,
        on_added,
    )
    bus.call_sync(
        "org.gnome.Mutter.ScreenCast",
        session_path,
        "org.gnome.Mutter.ScreenCast.Session",
        "Start",
        None,
        None,
        Gio.DBusCallFlags.NONE,
        -1,
        None,
    )
    loop.run()
    bus.signal_unsubscribe(sub)
    node_id = node_box["node_id"]
    log(f"virtual monitor created: node_id={node_id} codec={codec}")

    run_capture(True, node_id, None, width, height, fps, quality, codec)


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--mode", choices=["wlr", "mirror", "grim", "extend", "test"], default="wlr")
    p.add_argument("--codec", choices=["h264", "jpeg"], default="h264")
    p.add_argument("--width", type=int, default=1280)
    p.add_argument("--height", type=int, default=800)
    p.add_argument("--fps", type=int, default=60)
    p.add_argument("--quality", type=int, default=60)
    p.add_argument("--output", type=str, default=None)
    args = p.parse_args()

    if args.mode == "test":
        run_capture(
            False,
            None,
            None,
            args.width,
            args.height,
            args.fps,
            args.quality,
            args.codec,
        )
    elif args.mode == "wlr":
        run_wlr_capture(args.width, args.height, args.fps, args.quality, args.codec, args.output)
    elif args.mode == "grim":
        run_grim_capture(args.width, args.height, args.fps, args.quality, args.codec)
    elif args.mode == "mirror":
        portal_mirror(args.width, args.height, args.fps, args.quality, args.codec)
    elif args.mode == "extend":
        mutter_extend(args.width, args.height, args.fps, args.quality, args.codec)


if __name__ == "__main__":
    main()
