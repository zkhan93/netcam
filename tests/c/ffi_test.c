/* Exercise the netcam C API the way the macOS Camera Extension uses it.
 * Build+run: tests/c/run.sh  (needs a netcam sender on 127.0.0.1:5021) */
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include "netcam.h"

struct counts { int frames, bright, size_ok; };

static void on_frame(void *ctx, const uint8_t *yuyv, uint32_t w, uint32_t h, uint32_t bpr) {
    struct counts *c = ctx;
    c->frames++;
    if (w == 640 && h == 360 && bpr == 1280) c->size_ok++;
    /* the test pattern's left bar is light grey (Y ~ 180); the no-signal card is dark (Y 40) */
    if (yuyv[(h / 2) * bpr + 8] > 120) c->bright++;
}

int main(void) {
    struct counts c = {0};
    printf("netcam %s\n", netcam_version());
    netcam_receiver *r = netcam_receiver_start("127.0.0.1:5020", "127.0.0.1:5021", 640, 360, 30, NETCAM_PIXEL_YUYV, on_frame, &c);
    if (!r) { printf("FAIL: start\n"); return 1; }
    sleep(4);
    netcam_receiver_stop(r);
    int after = c.frames;
    usleep(200000);
    printf("frames %d, stream frames %d, size ok %d, callbacks after stop %d\n",
           c.frames, c.bright, c.size_ok, c.frames - after);
    int ok = c.frames > 90 && c.bright > 60 && c.size_ok == c.frames && c.frames == after;
    /* a busy port must give NULL, not crash */
    netcam_receiver *a = netcam_receiver_start("127.0.0.1:5022", NULL, 640, 360, 30, NETCAM_PIXEL_UYVY, on_frame, &c);
    netcam_receiver *b = netcam_receiver_start("127.0.0.1:5022", NULL, 640, 360, 30, NETCAM_PIXEL_UYVY, on_frame, &c);
    ok = ok && a && !b;
    netcam_receiver_stop(a);
    netcam_receiver_stop(NULL);
    printf("%s\n", ok ? "PASS" : "FAIL");
    return ok ? 0 : 1;
}
