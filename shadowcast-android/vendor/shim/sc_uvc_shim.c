/* Thin C shim between Rust and libuvc.
 *
 * Rust treats uvc_context_t / uvc_device_handle_t / uvc_frame_t as opaque
 * pointers; every field access and by-value struct (uvc_stream_ctrl_t) is
 * handled here, compiled against the vendored headers in the same build —
 * so there is no Rust-side struct layout to drift out of sync. */

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include <libusb.h>
#include "libuvc/libuvc.h"

/* Open a UVC device over a file descriptor obtained from Android's
 * UsbDeviceConnection. The fd stays owned by the Java side: libusb's
 * wrap_sys_device contract is that libusb_close never closes it.
 * Returns 0 on success, a negative uvc_error_t otherwise. */
int sc_open(int fd, uvc_context_t **out_ctx, uvc_device_handle_t **out_devh) {
    *out_ctx = NULL;
    *out_devh = NULL;
    /* Android blocks usbfs enumeration; must be set before the context is
     * created (NULL ctx = default option for subsequently created contexts). */
    libusb_set_option(NULL, LIBUSB_OPTION_NO_DEVICE_DISCOVERY);
    uvc_error_t res = uvc_init(out_ctx, NULL);
    if (res < 0)
        return (int)res;
    res = uvc_wrap(fd, *out_ctx, out_devh);
    if (res < 0) {
        uvc_exit(*out_ctx);
        *out_ctx = NULL;
        return (int)res;
    }
    return 0;
}

void sc_close(uvc_context_t *ctx, uvc_device_handle_t *devh) {
    if (devh)
        uvc_close(devh);
    if (ctx)
        uvc_exit(ctx);
}

const char *sc_strerror(int err) {
    return uvc_strerror((uvc_error_t)err);
}

/* Enumerate supported formats. Only MJPEG and uncompressed-YUY2 are
 * reported (matching what the Rust pipeline can decode). fps derives from
 * the 100ns UVC frame interval. */
typedef void (*sc_format_cb)(void *user, int is_mjpeg, uint32_t width,
                             uint32_t height, uint32_t fps);

void sc_enum_formats(uvc_device_handle_t *devh, sc_format_cb cb, void *user) {
    const uvc_format_desc_t *fmt = uvc_get_format_descs(devh);
    for (; fmt; fmt = fmt->next) {
        int is_mjpeg;
        if (fmt->bDescriptorSubtype == UVC_VS_FORMAT_MJPEG) {
            is_mjpeg = 1;
        } else if (fmt->bDescriptorSubtype == UVC_VS_FORMAT_UNCOMPRESSED &&
                   memcmp(fmt->fourccFormat, "YUY2", 4) == 0) {
            is_mjpeg = 0;
        } else {
            continue;
        }
        for (const uvc_frame_desc_t *fr = fmt->frame_descs; fr; fr = fr->next) {
            if (fr->intervals) {
                for (const uint32_t *iv = fr->intervals; *iv; ++iv)
                    cb(user, is_mjpeg, fr->wWidth, fr->wHeight,
                       10000000u / *iv);
            } else if (fr->dwDefaultFrameInterval) {
                cb(user, is_mjpeg, fr->wWidth, fr->wHeight,
                   10000000u / fr->dwDefaultFrameInterval);
            }
        }
    }
}

/* Negotiate (probe/commit) and start streaming. The stream ctrl block is a
 * stack local: uvc_start_streaming copies it into the stream handle. */
int sc_start_stream(uvc_device_handle_t *devh, int is_mjpeg, int width,
                    int height, int fps, uvc_frame_callback_t *cb,
                    void *user) {
    uvc_stream_ctrl_t ctrl;
    enum uvc_frame_format ff =
        is_mjpeg ? UVC_FRAME_FORMAT_MJPEG : UVC_FRAME_FORMAT_YUYV;
    uvc_error_t res =
        uvc_get_stream_ctrl_format_size(devh, &ctrl, ff, width, height, fps);
    if (res < 0)
        return (int)res;
    res = uvc_start_streaming(devh, &ctrl, cb, user, 0);
    return (int)res;
}

void sc_stop_stream(uvc_device_handle_t *devh) {
    uvc_stop_streaming(devh);
}

/* Frame accessors (uvc_frame_t stays opaque to Rust). */
const uint8_t *sc_frame_data(const uvc_frame_t *f) {
    return (const uint8_t *)f->data;
}
size_t sc_frame_bytes(const uvc_frame_t *f) { return f->data_bytes; }
uint32_t sc_frame_width(const uvc_frame_t *f) { return f->width; }
uint32_t sc_frame_height(const uvc_frame_t *f) { return f->height; }
int sc_frame_is_mjpeg(const uvc_frame_t *f) {
    return f->frame_format == UVC_FRAME_FORMAT_MJPEG;
}
