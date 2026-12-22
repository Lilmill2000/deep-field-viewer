/* For the tests only (dfv_engine/tests/clib.rs): dav1d's struct layouts as the
 * C compiler sees them, against the hand-written bindings, and which
 * instruction set an open decoder really dispatches to. Built by
 * `build_app.ps1 -Deps` against dav1d's own headers. */
#ifdef __linux__
#define _GNU_SOURCE /* as dav1d's own build says: mem.h needs posix_memalign */
#endif
#include "config.h"

#include <stddef.h>

#include "dav1d/dav1d.h"
#include "src/internal.h"
#include "src/levels.h"

#define ITX(ext) void dav1d_inv_txfm_add_dct_dct_8x8_8bpc_##ext(void)
#if ARCH_X86
ITX(avx512icl);
ITX(avx2);
ITX(ssse3);
#else
ITX(neon);
#endif

/* The 8x8 DCT the 8-bit frames of this decoder were rebuilt with: 1 plain C,
 * 2 SSSE3 (there is no SSE4.1 one for 8 bits), 3 AVX2, 4 AVX-512, 5 NEON; 0 when no 8-bit frame was decoded. */
int dfv_probe_dav1d_level(const Dav1dContext *const c) {
    const void *const f = (const void *) c->dsp[0].itx.itxfm_add[TX_8X8][DCT_DCT];
    if (!f) return 0;
#if ARCH_X86
    if (f == (const void *) dav1d_inv_txfm_add_dct_dct_8x8_8bpc_avx512icl) return 4;
    if (f == (const void *) dav1d_inv_txfm_add_dct_dct_8x8_8bpc_avx2) return 3;
    if (f == (const void *) dav1d_inv_txfm_add_dct_dct_8x8_8bpc_ssse3) return 2;
#else
    if (f == (const void *) dav1d_inv_txfm_add_dct_dct_8x8_8bpc_neon) return 5;
#endif
    return 1;
}

/* Sizes and offsets in the order the test expects; returns how many. */
size_t dfv_probe_dav1d_layout(size_t *const out) {
    const size_t v[] = {
        sizeof(Dav1dSettings), offsetof(Dav1dSettings, n_threads), offsetof(Dav1dSettings, max_frame_delay),
        offsetof(Dav1dSettings, frame_size_limit), offsetof(Dav1dSettings, allocator), offsetof(Dav1dSettings, logger),
        offsetof(Dav1dSettings, strict_std_compliance), offsetof(Dav1dSettings, decode_frame_type),
        sizeof(Dav1dDataProps), sizeof(Dav1dData), offsetof(Dav1dData, sz), offsetof(Dav1dData, m),
        sizeof(Dav1dPicture), offsetof(Dav1dPicture, data), offsetof(Dav1dPicture, stride), offsetof(Dav1dPicture, p),
        offsetof(Dav1dPicture, m), offsetof(Dav1dPicture, content_light), offsetof(Dav1dPicture, ref),
        offsetof(Dav1dPicture, allocator_data),
        sizeof(Dav1dSequenceHeader), offsetof(Dav1dSequenceHeader, max_width), offsetof(Dav1dSequenceHeader, max_height),
        offsetof(Dav1dSequenceHeader, layout), offsetof(Dav1dSequenceHeader, pri), offsetof(Dav1dSequenceHeader, trc),
        offsetof(Dav1dSequenceHeader, mtrx), offsetof(Dav1dSequenceHeader, chr), offsetof(Dav1dSequenceHeader, hbd),
        offsetof(Dav1dSequenceHeader, color_range),
    };
    for (size_t i = 0; i < sizeof(v) / sizeof(*v); i++) out[i] = v[i];
    return sizeof(v) / sizeof(*v);
}
