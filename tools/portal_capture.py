#!/usr/bin/env python3
"""Low-latency PipeWire Wayland screen capture bridge for screen_go.

Modes:
  --mode mirror : xdg-desktop-portal ScreenCast with persisted restore_token
  --mode extend : GNOME Mutter CreateVirtualMonitor (not available on niri)
  --mode test   : GStreamer videotestsrc (no portal dialog, instant USB test)

Codecs:
  --codec h264  : Zero-latency libx264 (ultrafast, baseline, 0 B-frames) -> WebCodecs HW decode
  --codec jpeg  : Intel QuickSync qsvjpegenc (fallback: jpegenc idct-method=ifast)

Wire format to stdout:
  [u32 LE payload_len][u8 kind][payload bytes]
  kind: 0 = H.264 P-frame, 1 = H.264 IDR keyframe (with SPS+PPS), 2 = JPEG frame
"""

import argparse
import os
import select
import struct
import subprocess
import sys
import time
import gi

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


def spawn_x264(width: int, height: int, fps: int, crf: int) -> subprocess.Popen:
    cmd = [
        "ffmpeg",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "pipe:0",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-tune",
        "zerolatency",
        "-profile:v",
        "baseline",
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
        "6M",
        "-bufsize",
        "1M",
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
    stat_frames = 0
    stat_bytes = 0

    try:
        while True:
            sample = appsink.try_pull_sample(Gst.SECOND // 4)
            if sample is not None:
                buf = sample.get_buffer()
                ok, mapinfo = buf.map(Gst.MapFlags.READ)
                if ok:
                    try:
                        enc.stdin.write(mapinfo.data)
                        enc.stdin.flush()
                    finally:
                        buf.unmap(mapinfo)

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
                break
    except (BrokenPipeError, KeyboardInterrupt):
        return True
    finally:
        pipeline.set_state(Gst.State.NULL)
    return got_any


def make_common_prefix(width: int, height: int, fps: int, use_gl: bool, fmt: str) -> str:
    if use_gl:
        # `glupload` accepts BOTH memory:DMABuf (niri/Intel) AND plain system memory
        # without forcing a retry that tears down the PipeWire fd.
        pre = "! glupload ! glcolorconvert ! gldownload "
    else:
        pre = "! video/x-raw "
    return (
        f"{pre}"
        f"! queue max-size-buffers=1 leaky=downstream "
        f"! videorate drop-only=true skip-to-first=true max-rate={fps} "
        f"! videoconvert "
        f"! videoscale add-borders=true method=1 "
        f"! video/x-raw,format={fmt},width={width},height={height} "
    )


def run_capture(
    src_prefix: str, width: int, height: int, fps: int, quality: int, codec: str
) -> None:
    # Try the unified GL path first (handles niri DMA-BUF AND SHM on first try
    # without closing the portal PipeWire fd on a failed negotiation).
    if codec == "h264":
        crf = max(18, min(34, int(round(36 - (quality * 0.16)))))
        for use_gl in (True, False):
            common = make_common_prefix(width, height, fps, use_gl, "I420")
            pipe = (
                f"{src_prefix} {common}"
                f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
            )
            if run_gst_h264(pipe, width, height, fps, crf):
                return
            if use_gl:
                log("retrying without GL upload...")
        return

    # JPEG mode: try Intel QuickSync hardware JPEG first, then fast SW jpegenc.
    for use_gl in (True, False):
        common_qsv = make_common_prefix(width, height, fps, use_gl, "NV12")
        pipe_qsv = (
            f"{src_prefix} {common_qsv}"
            f"! qsvjpegenc quality={quality} "
            f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
        )
        if run_gst_jpeg(pipe_qsv):
            return
        common_sw = make_common_prefix(width, height, fps, use_gl, "I420")
        pipe_sw = (
            f"{src_prefix} {common_sw}"
            f"! jpegenc quality={quality} idct-method=ifast "
            f"! appsink name=out emit-signals=false max-buffers=1 drop=true sync=false"
        )
        if run_gst_jpeg(pipe_sw):
            return
        if use_gl:
            log("retrying JPEG without GL upload...")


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

    run_capture(
        f"pipewiresrc fd={pw_fd} path={node_id} do-timestamp=true keepalive-time=100",
        width,
        height,
        fps,
        quality,
        codec,
    )


def mutter_extend(width: int, height: int, fps: int, quality: int, codec: str) -> None:
    if os.environ.get("NIRI_SOCKET"):
        log(
            "niri does not expose org.gnome.Mutter.ScreenCast (RecordVirtual). "
            "Use --mode mirror on niri (with `niri msg action set-dynamic-cast-window` "
            "or a dummy HDMI plug / vkms virtual output for true extended display)."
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

    run_capture(
        f"pipewiresrc path={node_id} do-timestamp=true keepalive-time=100",
        width,
        height,
        fps,
        quality,
        codec,
    )


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--mode", choices=["mirror", "extend", "test"], default="test")
    p.add_argument("--codec", choices=["h264", "jpeg"], default="h264")
    p.add_argument("--width", type=int, default=1280)
    p.add_argument("--height", type=int, default=800)
    p.add_argument("--fps", type=int, default=60)
    p.add_argument("--quality", type=int, default=60)
    args = p.parse_args()

    if args.mode == "test":
        run_capture(
            "videotestsrc is-live=true pattern=smpte",
            args.width,
            args.height,
            args.fps,
            args.quality,
            args.codec,
        )
    elif args.mode == "mirror":
        portal_mirror(args.width, args.height, args.fps, args.quality, args.codec)
    elif args.mode == "extend":
        mutter_extend(args.width, args.height, args.fps, args.quality, args.codec)


if __name__ == "__main__":
    main()
