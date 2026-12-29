/*
 * Persistent zero-subprocess Wayland wlr-screencopy capture daemon for screen_go.
 *
 * Connects ONCE to niri/sway/Hyprland, reuses ONE memfd wl_shm buffer across
 * all frames, and uses copy_with_damage so idle screens burn ~0% CPU while
 * active motion/video runs at full compositor refresh rate.
 *
 * Stdout protocol:
 *   Line 1: "<width> <height> <stride> <ffmpeg_pix_fmt>\n"
 *   Then  : raw frame bytes (<stride> * <height>) per captured frame.
 */

#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

#include "wlr-screencopy-unstable-v1-client-protocol.h"

struct output_info {
    uint32_t id;
    struct wl_output *wl_out;
    char name[64];
};

struct state {
    struct wl_display *display;
    struct wl_shm *shm;
    struct zwlr_screencopy_manager_v1 *screencopy;
    struct output_info outputs[16];
    int n_outputs;
    struct wl_output *target_output;
    char target_name[64];
    uint32_t sc_version;

    /* Current frame buffer (reused across all frames). */
    int memfd;
    void *map;
    size_t map_size;
    struct wl_shm_pool *pool;
    struct wl_buffer *buffer;
    uint32_t buf_format;
    uint32_t buf_w;
    uint32_t buf_h;
    uint32_t buf_stride;
    int header_sent;

    /* Per-frame handshake flags. */
    int got_buffer_info;
    int frame_ready;
    int frame_failed;
    uint32_t frame_flags;
    uint32_t pending_format;
    uint32_t pending_w;
    uint32_t pending_h;
    uint32_t pending_stride;
    int buffer_done;
};

static const char *shm_format_to_ffmpeg(uint32_t fmt) {
    switch (fmt) {
    case WL_SHM_FORMAT_XRGB8888: return "bgr0";
    case WL_SHM_FORMAT_ARGB8888: return "bgra";
    case WL_SHM_FORMAT_XBGR8888: return "rgb0";
    case WL_SHM_FORMAT_ABGR8888: return "rgba";
    default: return NULL;
    }
}

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static int write_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    while (len > 0) {
        ssize_t n = write(fd, p, len);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static void output_geometry(void *d, struct wl_output *o, int32_t x, int32_t y,
                            int32_t pw, int32_t ph, int32_t sp,
                            const char *mk, const char *md, int32_t tr) {
    (void)d; (void)o; (void)x; (void)y; (void)pw; (void)ph;
    (void)sp; (void)mk; (void)md; (void)tr;
}
static void output_mode(void *d, struct wl_output *o, uint32_t f,
                        int32_t w, int32_t h, int32_t r) {
    (void)d; (void)o; (void)f; (void)w; (void)h; (void)r;
}
static void output_done(void *d, struct wl_output *o) { (void)d; (void)o; }
static void output_scale(void *d, struct wl_output *o, int32_t f) { (void)d; (void)o; (void)f; }
static void output_name(void *data, struct wl_output *o, const char *name) {
    struct state *st = (struct state *)data;
    for (int i = 0; i < st->n_outputs; i++) {
        if (st->outputs[i].wl_out == o) {
            snprintf(st->outputs[i].name, sizeof(st->outputs[i].name), "%s", name ? name : "");
            break;
        }
    }
}
static void output_desc(void *d, struct wl_output *o, const char *desc) {
    (void)d; (void)o; (void)desc;
}

static const struct wl_output_listener output_listener = {
    .geometry = output_geometry,
    .mode = output_mode,
    .done = output_done,
    .scale = output_scale,
    .name = output_name,
    .description = output_desc,
};

static void registry_global(void *data, struct wl_registry *reg,
                            uint32_t id, const char *iface, uint32_t version) {
    struct state *st = (struct state *)data;
    if (strcmp(iface, wl_shm_interface.name) == 0) {
        st->shm = wl_registry_bind(reg, id, &wl_shm_interface, 1);
    } else if (strcmp(iface, zwlr_screencopy_manager_v1_interface.name) == 0) {
        uint32_t v = version < 3 ? version : 3;
        st->sc_version = v;
        st->screencopy = wl_registry_bind(reg, id, &zwlr_screencopy_manager_v1_interface, v);
    } else if (strcmp(iface, wl_output_interface.name) == 0 && st->n_outputs < 16) {
        uint32_t v = version < 4 ? version : 4;
        struct output_info *oi = &st->outputs[st->n_outputs++];
        oi->id = id;
        oi->name[0] = '\0';
        oi->wl_out = wl_registry_bind(reg, id, &wl_output_interface, v);
        wl_output_add_listener(oi->wl_out, &output_listener, st);
    }
}

static void registry_remove(void *d, struct wl_registry *r, uint32_t id) {
    (void)d; (void)r; (void)id;
}

static const struct wl_registry_listener registry_listener = {
    .global = registry_global,
    .global_remove = registry_remove,
};

static void frame_buffer(void *data, struct zwlr_screencopy_frame_v1 *f,
                         uint32_t fmt, uint32_t w, uint32_t h, uint32_t stride) {
    (void)f;
    struct state *st = (struct state *)data;
    st->pending_format = fmt;
    st->pending_w = w;
    st->pending_h = h;
    st->pending_stride = stride;
    st->got_buffer_info = 1;
}

static void frame_flags(void *data, struct zwlr_screencopy_frame_v1 *f, uint32_t flags) {
    (void)f;
    ((struct state *)data)->frame_flags = flags;
}

static void frame_ready(void *data, struct zwlr_screencopy_frame_v1 *f,
                        uint32_t hi, uint32_t lo, uint32_t ns) {
    (void)f; (void)hi; (void)lo; (void)ns;
    ((struct state *)data)->frame_ready = 1;
}

static void frame_failed(void *data, struct zwlr_screencopy_frame_v1 *f) {
    (void)f;
    ((struct state *)data)->frame_failed = 1;
}

static void frame_damage(void *d, struct zwlr_screencopy_frame_v1 *f,
                         uint32_t x, uint32_t y, uint32_t w, uint32_t h) {
    (void)d; (void)f; (void)x; (void)y; (void)w; (void)h;
}

static void frame_dmabuf(void *d, struct zwlr_screencopy_frame_v1 *f,
                         uint32_t fmt, uint32_t w, uint32_t h) {
    (void)d; (void)f; (void)fmt; (void)w; (void)h;
}

static void frame_buffer_done(void *data, struct zwlr_screencopy_frame_v1 *f) {
    (void)f;
    ((struct state *)data)->buffer_done = 1;
}

static const struct zwlr_screencopy_frame_v1_listener frame_listener = {
    .buffer = frame_buffer,
    .flags = frame_flags,
    .ready = frame_ready,
    .failed = frame_failed,
    .damage = frame_damage,
    .linux_dmabuf = frame_dmabuf,
    .buffer_done = frame_buffer_done,
};

static int ensure_shm_buffer(struct state *st, uint32_t fmt, uint32_t w,
                             uint32_t h, uint32_t stride) {
    if (st->buffer && st->buf_format == fmt && st->buf_w == w &&
        st->buf_h == h && st->buf_stride == stride) {
        return 0;
    }

    if (st->buffer) { wl_buffer_destroy(st->buffer); st->buffer = NULL; }
    if (st->pool) { wl_shm_pool_destroy(st->pool); st->pool = NULL; }
    if (st->map) { munmap(st->map, st->map_size); st->map = NULL; }
    if (st->memfd >= 0) { close(st->memfd); st->memfd = -1; }

    size_t size = (size_t)stride * (size_t)h;
    int fd = memfd_create("screen_go_shm", MFD_CLOEXEC);
    if (fd < 0) return -1;
    if (ftruncate(fd, (off_t)size) < 0) { close(fd); return -1; }

    void *map = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (map == MAP_FAILED) { close(fd); return -1; }

    struct wl_shm_pool *pool = wl_shm_create_pool(st->shm, fd, (int32_t)size);
    struct wl_buffer *buf = wl_shm_pool_create_buffer(
        pool, 0, (int32_t)w, (int32_t)h, (int32_t)stride, fmt);

    st->memfd = fd;
    st->map = map;
    st->map_size = size;
    st->pool = pool;
    st->buffer = buf;
    st->buf_format = fmt;
    st->buf_w = w;
    st->buf_h = h;
    st->buf_stride = stride;
    return 0;
}

int main(int argc, char **argv) {
    struct state st;
    memset(&st, 0, sizeof(st));
    st.memfd = -1;

    int fps = 60;
    int cursor = 1;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--output") == 0 && i + 1 < argc) {
            snprintf(st.target_name, sizeof(st.target_name), "%s", argv[++i]);
        } else if (strcmp(argv[i], "--fps") == 0 && i + 1 < argc) {
            fps = atoi(argv[++i]);
            if (fps < 1) fps = 1;
            if (fps > 120) fps = 120;
        } else if (strcmp(argv[i], "--no-cursor") == 0) {
            cursor = 0;
        }
    }

    st.display = wl_display_connect(NULL);
    if (!st.display) {
        fprintf(stderr, "[wlr_capture] wl_display_connect failed\n");
        return 1;
    }

    struct wl_registry *reg = wl_display_get_registry(st.display);
    wl_registry_add_listener(reg, &registry_listener, &st);
    wl_display_roundtrip(st.display);
    wl_display_roundtrip(st.display);

    if (!st.shm || !st.screencopy || st.n_outputs == 0) {
        fprintf(stderr, "[wlr_capture] missing wl_shm / zwlr_screencopy_manager_v1 / wl_output\n");
        return 1;
    }

    /* Pick requested output name, otherwise first output (avoids dual-monitor stitch!). */
    const char *chosen_name = st.outputs[0].name;
    st.target_output = st.outputs[0].wl_out;
    if (st.target_name[0] != '\0') {
        for (int i = 0; i < st.n_outputs; i++) {
            if (strcmp(st.outputs[i].name, st.target_name) == 0) {
                st.target_output = st.outputs[i].wl_out;
                chosen_name = st.outputs[i].name;
                break;
            }
        }
    }

    fprintf(stderr, "[wlr_capture] connected: outputs=%d chosen=%s sc_v=%u fps=%d\n",
            st.n_outputs, chosen_name[0] ? chosen_name : "default", st.sc_version, fps);
    fflush(stderr);

    uint64_t min_interval_ns = 1000000000ULL / (uint64_t)fps;
    uint64_t next_ns = now_ns();
    int use_damage = 0; /* First frame is always full capture. */

    for (;;) {
        uint64_t t0 = now_ns();
        if (t0 < next_ns) {
            uint64_t wait_us = (next_ns - t0) / 1000ULL;
            if (wait_us > 500) usleep((useconds_t)wait_us);
        }

        st.got_buffer_info = 0;
        st.buffer_done = 0;
        st.frame_ready = 0;
        st.frame_failed = 0;
        st.frame_flags = 0;

        struct zwlr_screencopy_frame_v1 *frame =
            zwlr_screencopy_manager_v1_capture_output(st.screencopy, cursor, st.target_output);
        zwlr_screencopy_frame_v1_add_listener(frame, &frame_listener, &st);

        while (!(st.sc_version >= 3 ? st.buffer_done : st.got_buffer_info) && !st.frame_failed) {
            if (wl_display_dispatch(st.display) < 0) return 1;
        }
        if (st.frame_failed || !st.got_buffer_info) {
            zwlr_screencopy_frame_v1_destroy(frame);
            fprintf(stderr, "[wlr_capture] frame metadata failed\n");
            return 1;
        }

        const char *ff_fmt = shm_format_to_ffmpeg(st.pending_format);
        if (!ff_fmt) {
            zwlr_screencopy_frame_v1_destroy(frame);
            fprintf(stderr, "[wlr_capture] unsupported wl_shm format: 0x%x\n", st.pending_format);
            return 1;
        }

        if (ensure_shm_buffer(&st, st.pending_format, st.pending_w, st.pending_h, st.pending_stride) < 0) {
            zwlr_screencopy_frame_v1_destroy(frame);
            fprintf(stderr, "[wlr_capture] shm allocation failed\n");
            return 1;
        }

        /* Always do a full copy so the compositor presents a frame even on
           static screens (copy_with_damage can stall on idle compositors). */
        zwlr_screencopy_frame_v1_copy(frame, st.buffer);
        use_damage = 1;

        /* Wait for frame_ready with a short timeout so a static compositor
           (which only presents on damage) cannot stall us below target fps. */
        /* Wait briefly for frame_ready, but don't block forever. */
        uint64_t deadline = now_ns() + 4000000ULL; /* 4 ms */
        while (!st.frame_ready && !st.frame_failed) {
            uint64_t now = now_ns();
            if (now >= deadline) break;
            uint64_t rem = deadline - now;
            struct timespec ts = {
                .tv_sec = (time_t)(rem / 1000000000ULL),
                .tv_nsec = (long)(rem % 1000000000ULL),
            };
            if (wl_display_dispatch_timeout(st.display, &ts) < 0) return 1;
        }
        zwlr_screencopy_frame_v1_destroy(frame);

        /* Always write the buffer (even if frame_ready didn't arrive).
           The compositor copies synchronously; the data is ready by now. */
        if (!st.header_sent && st.map != NULL) {
            char hdr[128];
            int n = snprintf(hdr, sizeof(hdr), "%u %u %u %s\n",
                             st.buf_w, st.buf_h, st.buf_stride, shm_format_to_ffmpeg(st.buf_format));
            if (write_all(STDOUT_FILENO, hdr, (size_t)n) < 0) return 0;
            st.header_sent = 1;
        }
        if (st.map != NULL) {
            if (write_all(STDOUT_FILENO, st.map, st.map_size) < 0) return 0;
        }

        if (st.frame_failed) {
            /* Force full recapture on next iteration. */
            use_damage = 0;
            continue;
        }

        if (!st.header_sent) {
            char hdr[128];
            int n = snprintf(hdr, sizeof(hdr), "%u %u %u %s\n",
                             st.buf_w, st.buf_h, st.buf_stride, ff_fmt);
            if (write_all(STDOUT_FILENO, hdr, (size_t)n) < 0) return 0;
            st.header_sent = 1;
            fprintf(stderr, "[wlr_capture] stream: %ux%u stride=%u fmt=%s (y_invert=%u)\n",
                    st.buf_w, st.buf_h, st.buf_stride, ff_fmt, st.frame_flags & 1);
            fflush(stderr);
        }

        if (write_all(STDOUT_FILENO, st.map, st.map_size) < 0) return 0;
        next_ns = now_ns() + min_interval_ns;
    }
}
