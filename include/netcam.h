/* netcam C API: run the netcam receiver inside another program (the macOS
 * Camera Extension) and get every camera frame through a callback.
 * Link with libnetcam.a (cargo build --release --lib). */
#ifndef NETCAM_H
#define NETCAM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Pixel layouts for frames (both packed 4:2:2, BT.601 limited range). */
#define NETCAM_PIXEL_YUYV 0u /* Y0 Cb Y1 Cr - V4L2 YUYV, CoreVideo 'yuvs' */
#define NETCAM_PIXEL_UYVY 1u /* Cb Y0 Cr Y1 - CoreVideo '2vuy' (macOS cameras) */

/* One frame in the requested pixel layout, width*2 bytes per row. Called on netcam's receive thread at
 * the camera frame rate; frames are "no signal" cards while no stream arrives.
 * `yuyv` is only valid during the call. */
typedef void (*netcam_frame_cb)(void *ctx, const uint8_t *pixels,
                                uint32_t width, uint32_t height,
                                uint32_t bytes_per_row);

typedef struct netcam_receiver netcam_receiver;

/* Start receiving in a background thread.
 *   listen: UDP address for RTP, e.g. "0.0.0.0:5000" (NULL = that default)
 *   from:   sender to subscribe to, e.g. "192.168.1.104" (NULL = broadcast
 *           on the local network; any netcam sender answers)
 * Returns NULL on error (bad arguments, port in use); see stderr. */
netcam_receiver *netcam_receiver_start(const char *listen, const char *from,
                                       uint32_t width, uint32_t height,
                                       uint32_t fps, uint32_t pixel_format,
                                       netcam_frame_cb cb,
                                       void *ctx);

/* Stop the thread, wait for it, free the receiver. No callbacks after this
 * returns. NULL is ignored. */
void netcam_receiver_stop(netcam_receiver *r);

/* Library version, e.g. "0.1.0" (static string). */
const char *netcam_version(void);

#ifdef __cplusplus
}
#endif
#endif
