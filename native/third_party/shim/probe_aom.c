/* For the tests only (dfv_engine/tests/clib.rs): libaom's struct layouts as
 * the C compiler sees them, against the hand-written bindings, and which
 * instruction set its encoder dispatches to. Built by `build_app.ps1 -Deps`
 * against libaom's own headers. */
#include <stddef.h>

#include "aom/aom_encoder.h"
#include "aom/aomcx.h"
#include "config/aom_config.h"
#include "config/aom_dsp_rtcd.h"

/* The 64x64 sum of differences the encoder uses: 1 SSE2, 3 AVX2, 4 AVX-512
 * (only with its CONFIG_HIGHWAY; it has no SSE4.1 one), 5 NEON, with the dot
 * product or without; 0 before the first encoder was made. */
int dfv_probe_aom_level(void) {
    const void *const f = (const void *) aom_sad64x64;
    if (!f) return 0;
#if CONFIG_HIGHWAY && HAVE_AVX512
    if (f == (const void *) aom_sad64x64_avx512) return 4;
#endif
#if HAVE_AVX2
    if (f == (const void *) aom_sad64x64_avx2) return 3;
#endif
#if HAVE_NEON
    if (f == (const void *) aom_sad64x64_neon) return 5;
#endif
#if HAVE_NEON_DOTPROD
    if (f == (const void *) aom_sad64x64_neon_dotprod) return 5;
#endif
    return 1;
}

int dfv_probe_aom_abi(void) { return AOM_ENCODER_ABI_VERSION; }

/* Sizes and offsets in the order the test expects; returns how many. */
size_t dfv_probe_aom_layout(size_t *const out) {
    const size_t v[] = {
        sizeof(aom_codec_ctx_t), sizeof(aom_codec_enc_cfg_t), offsetof(aom_codec_enc_cfg_t, g_threads),
        offsetof(aom_codec_enc_cfg_t, g_w), offsetof(aom_codec_enc_cfg_t, g_limit),
        offsetof(aom_codec_enc_cfg_t, g_bit_depth), offsetof(aom_codec_enc_cfg_t, g_lag_in_frames),
        offsetof(aom_codec_enc_cfg_t, rc_end_usage), offsetof(aom_codec_enc_cfg_t, rc_min_quantizer),
        offsetof(aom_codec_enc_cfg_t, monochrome), offsetof(aom_codec_enc_cfg_t, encoder_cfg),
        sizeof(aom_image_t), offsetof(aom_image_t, monochrome), offsetof(aom_image_t, d_w),
        offsetof(aom_image_t, planes), offsetof(aom_image_t, stride), offsetof(aom_image_t, img_data),
        offsetof(aom_image_t, fb_priv), sizeof(aom_codec_cx_pkt_t), offsetof(aom_codec_cx_pkt_t, data.frame.buf),
        offsetof(aom_codec_cx_pkt_t, data.frame.sz),
    };
    for (size_t i = 0; i < sizeof(v) / sizeof(*v); i++) out[i] = v[i];
    return sizeof(v) / sizeof(*v);
}
