/* A picture in three spatial layers, for make.py's `avif_layer*` files:
 * neither Pillow nor imagecodecs writes any. make.py holds what this wrote;
 * to make it again, in Git Bash, with the PATH of `build_app.ps1 -Env` and
 * the libraries of `-Deps`:
 *
 *   L=native/third_party/out/libaom-3.15.3
 *   gcc -O2 -I$L/include layers.c -L$L/lib -ldfv_aom -lwinpthread -o layers
 *   layers layers.obu && base64 layers.obu
 *
 * 90 x 66 pixels, 8-bit 4:2:0, full range: layer 0 at half the size, 1 whole
 * and coarse, 2 whole and fine. */
#include <stdio.h>

#include "aom/aom_encoder.h"
#include "aom/aomcx.h"

enum { W = 90, H = 66 };

int main(int n, char **v) {
    aom_codec_enc_cfg_t c;
    aom_codec_ctx_t x;
    aom_codec_iface_t *const av1 = aom_codec_av1_cx();
    FILE *const f = n > 1 ? fopen(v[1], "wb") : NULL;
    if (!f || aom_codec_enc_config_default(av1, &c, AOM_USAGE_GOOD_QUALITY)) return 1;
    c.g_w = W;
    c.g_h = H;
    c.g_limit = c.g_lag_in_frames = 0;
    c.g_threads = 1;
    c.rc_end_usage = AOM_Q;
    if (aom_codec_enc_init(&x, av1, &c, 0)) return 2;
    aom_codec_control(&x, AOME_SET_NUMBER_SPATIAL_LAYERS, 3);
    aom_codec_control(&x, AOME_SET_CPUUSED, 4);
    aom_codec_control(&x, AV1E_SET_COLOR_RANGE, 1);
    aom_image_t *const g = aom_img_alloc(NULL, AOM_IMG_FMT_I420, W, H, 16);
    g->range = AOM_CR_FULL_RANGE;
    /* A ramp with darker squares on it, its colour changing across and down. */
    for (int y = 0; y < H; y++)
        for (int k = 0; k < W; k++) g->planes[0][y * g->stride[0] + k] = 60 + 2 * k - ((k / 15 + y / 11) % 2 ? 40 : 0);
    for (int y = 0; y < H / 2; y++)
        for (int k = 0; k < W / 2; k++) {
            g->planes[1][y * g->stride[1] + k] = 90 + 2 * k;
            g->planes[2][y * g->stride[2] + k] = 160 - 2 * y;
        }
    for (int l = 0; l < 3; l++) {
        static const int coarse[] = {40, 55, 8};
        aom_scaling_mode_t s = {l ? AOME_NORMAL : AOME_ONETWO, l ? AOME_NORMAL : AOME_ONETWO};
        aom_codec_control(&x, AOME_SET_SPATIAL_LAYER_ID, l);
        aom_codec_control(&x, AOME_SET_CQ_LEVEL, coarse[l]);
        aom_codec_control(&x, AOME_SET_SCALEMODE, &s);
        const long key = AOM_EFLAG_FORCE_KF;
        const long after = AOM_EFLAG_NO_REF_GF | AOM_EFLAG_NO_REF_ARF | AOM_EFLAG_NO_REF_BWD | AOM_EFLAG_NO_REF_ARF2;
        if (aom_codec_encode(&x, g, 0, 1, l ? after : key)) return 3;
        aom_codec_iter_t at = NULL;
        for (const aom_codec_cx_pkt_t *p; (p = aom_codec_get_cx_data(&x, &at));)
            if (p->kind == AOM_CODEC_CX_FRAME_PKT) fwrite(p->data.frame.buf, 1, p->data.frame.sz, f);
    }
    return fclose(f);
}
