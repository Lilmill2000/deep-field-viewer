/* For the tests only (dfv_engine/tests/clib.rs): OpenJPEG's struct layouts as
 * the C compiler sees them, against the hand-written bindings. Built by
 * `build_app.ps1 -Deps` against OpenJPEG's own header. */
#include <stddef.h>

#include "openjpeg.h"

/* Sizes and offsets in the order the test expects; returns how many. */
size_t dfv_probe_openjp2_layout(size_t *const out) {
    const size_t v[] = {
        sizeof(opj_dparameters_t), offsetof(opj_dparameters_t, infile), offsetof(opj_dparameters_t, decod_format),
        offsetof(opj_dparameters_t, flags), sizeof(opj_image_comp_t), offsetof(opj_image_comp_t, prec),
        offsetof(opj_image_comp_t, sgnd), offsetof(opj_image_comp_t, data), offsetof(opj_image_comp_t, alpha),
        sizeof(opj_image_t), offsetof(opj_image_t, numcomps), offsetof(opj_image_t, color_space),
        offsetof(opj_image_t, comps), offsetof(opj_image_t, icc_profile_buf), offsetof(opj_image_t, icc_profile_len),
    };
    for (size_t i = 0; i < sizeof(v) / sizeof(*v); i++) out[i] = v[i];
    return sizeof(v) / sizeof(*v);
}
