/* libaom's encoder for one picture (dfv_engine/src/export/avif.rs): what it
 * does alone, before its threads have work, done on all of them, with the same
 * result. libaom calls these in place of its own (the edits in build_deps.py):
 *
 *   dfv_aom_take     av1_copy_and_extend_frame, of the picture into libaom's
 *                    own buffer: Rust writes it there straight away;
 *   dfv_aom_screen   av1_set_screen_content_options: is it a photo or a
 *                    screen? Counted while the picture is written;
 *   dfv_aom_scaling  av1_set_mb_ssim_rdmult_scaling: how lively each 16 x 16
 *                    pixels are, against all of them;
 *   dfv_aom_strengths   search_one_dual's sums, of all 64 x 64 pixels;
 *   dfv_aom_row      says that a row of a tile is encoded, or written, for
 *                    the bar;
 *   dfv_aom_zero     memset to 0, of a megabyte and more;
 *   dfv_aom_zeroed   memory of zeroes, which the system gives as it is used;
 *   dfv_aom_narrow, dfv_aom_widen   the coefficients kept for the whole
 *                    picture, of which 8 bits a sample need 16: half of 12
 *                    bytes a pixel, the most of what an encode takes.
 *
 * Called without Rust's side (dfv_aom_hooks), each does what libaom's does.
 *
 * And three loops that libaom has in plain C only, with AVX2; 0 without it:
 *
 *   dfv_aom_quantize_fp, dfv_aom_quantize_b    with quantizer matrices, as
 *                    TUNE_IQ uses them: a tenth of a photo's time;
 *   dfv_aom_gradients  lowbd_compute_gradient_info_sb. */
#include <math.h>
#include <stdlib.h>
#include <string.h>

#include "aom_mem/aom_mem.h"
#include "av1/encoder/encoder.h"
#include "av1/encoder/encoder_utils.h"
#include "av1/encoder/extend.h"
#include "av1/encoder/intra_mode_search.h"
#include "av1/encoder/pickcdef.h"
#include "av1/encoder/rdopt_utils.h"
#include "config/av1_rtcd.h"

/* f(arg, i) for every i in 0..n, on the threads of the encode under way. */
typedef void (*spread_fn)(void (*f)(void *arg, int i), void *arg, int n);
/* The picture into the planes, with `border` more pixels at both ends of each
 * row, of 1 or 2 bytes a sample; NULL for those that it doesn't have. 1, 0 when
 * there is none after all, -1 when nobody has one. */
typedef int (*take_fn)(uint8_t *const planes[3], const int strides[3], int width, int height, int border, int bytes);
/* What dfv_aom_count counted, all rows added up; 0 when nobody did. */
typedef int (*counts_fn)(int64_t counts[3]);

/* One of `of` rows of superblocks of the tiles is encoded, or its bits are
 * written; on any thread. */
typedef void (*row_fn)(int written, int of);

static spread_fn volatile spread;
static take_fn volatile take;
static counts_fn volatile counts_of;
static row_fn volatile row_done;

void dfv_aom_hooks(spread_fn s, take_fn t, counts_fn c, row_fn r) {
    spread = s;
    take = t;
    counts_of = c;
    row_done = r;
}

void dfv_aom_row(const AV1_COMMON *cm, const int written) {
    const row_fn r = row_done;
    /* (A tile ends where a superblock does.) */
    if (r) r(written, cm->tiles.cols * CEIL_POWER_OF_TWO(cm->mi_params.mi_rows, cm->seq_params->mib_size_log2));
}

int dfv_aom_take(const YV12_BUFFER_CONFIG *src, YV12_BUFFER_CONFIG *dst) {
    const take_fn t = take;
    /* (`src` has no planes to speak of; without colours only the first is ever read.) */
    const int border = dst->border, bytes = dst->flags & YV12_FLAG_HIGHBITDEPTH ? 2 : 1, planes = src->monochrome ? 1 : 3;
    uint8_t *to[3];
    for (int p = 0; p < 3; p++) to[p] = p >= planes ? NULL : bytes == 2 ? (uint8_t *) CONVERT_TO_SHORTPTR(dst->buffers[p]) : dst->buffers[p];
    int done = -1;
    /* (Below, the border is all there is: libaom's rows end at a multiple of 8.) */
    if (t && (planes == 1 || (!dst->subsampling_x && !dst->subsampling_y)) && border >= 64)
        done = t(to, (const int[3]){dst->y_stride, dst->uv_stride, dst->uv_stride}, dst->y_crop_width, dst->y_crop_height, border, bytes);
    if (done < 0) {
        av1_copy_and_extend_frame(src, dst);
        return 1;
    }
    if (!done) return 0;
    for (int p = 0; p < planes; p++) {
        const ptrdiff_t stride = (ptrdiff_t) (p ? dst->uv_stride : dst->y_stride) * bytes;
        uint8_t *const first = to[p] - border * bytes, *const last = first + stride * (dst->y_crop_height - 1);
        const size_t size = ((size_t) dst->y_crop_width + 2 * (size_t) border) * bytes;
        for (int i = 1; i <= border; i++) {
            memcpy(first - stride * i, first, size);
            memcpy(last + stride * i, last, size);
        }
    }
    return 1;
}

/* ---- photo or screen ---- */

enum { SIDE = 16, AREA = SIDE * SIDE };

/* av1_get_perpixel_variance of 16 x 16 pixels. */
static int variance(const uint8_t *p, const ptrdiff_t stride) {
    int sum = 0, squares = 0;
    for (int y = 0; y < SIDE; y++, p += stride)
        for (int x = 0; x < SIDE; x++) {
            const int d = p[x] - 128;
            sum += d;
            squares += d * d;
        }
    const unsigned var = (unsigned) squares - (unsigned) (((int64_t) sum * sum) / AREA);
    return (int) ((var + AREA / 2) >> 8);
}

/* One row of 16 x 16 blocks of the luma, `row` its number, added to `n`. With
 * loss, estimate_screen_content_antialiasing_aware's counts, of every other
 * block: those a palette fits, those that may stand elsewhere, a photo's.
 * Without, estimate_screen_content's two. */
void dfv_aom_count(const uint8_t *y, const ptrdiff_t stride, const int width, const int row, const int lossless, int64_t n[3]) {
    if (lossless) {
        for (int x = 0; x + SIDE <= width; x += SIDE) {
            int colours;
            if (av1_count_colors_with_threshold(y + x, (int) stride, SIDE, SIDE, 4, &colours) && colours > 1) {
                n[0]++;
                n[1] += variance(y + x, stride) > 0;
            }
        }
        return;
    }
    for (int x = row % 2 ? SIDE : 0; x + SIDE <= width; x += 2 * SIDE) {
        const uint8_t *const b = y + x;
        int colours;
        if (!av1_count_colors_with_threshold(b, (int) stride, SIDE, SIDE, 40, &colours)) {
            n[2]++;
        } else if (colours > 4) {
            uint8_t grown[AREA];
            av1_dilate_block(b, (int) stride, grown, SIDE, SIDE, SIDE);
            if (av1_count_colors_with_threshold(grown, SIDE, SIDE, SIDE, 6, &colours) && variance(b, stride) > 5) {
                n[0]++;
                n[1]++;
            }
        } else if (colours > 1) {
            n[0]++;
            n[1] += variance(b, stride) > 5;
        }
    }
}

void dfv_aom_screen(AV1_COMP *cpi, FeatureFlags *features) {
    const AV1EncoderConfig *const cfg = &cpi->oxcf;
    const bool aware = cfg->algo_cfg.screen_detection_mode == AOM_SCREEN_DETECTION_ANTIALIASING_AWARE;
    const counts_fn c = counts_of;
    int64_t n[3];
    if (cpi->common.seq_params->force_screen_content_tools != 2 || cfg->tune_cfg.content == AOM_CONTENT_SCREEN || cfg->mode != ALLINTRA ||
        cpi->sf.rt_sf.use_nonrd_pick_mode || aware == is_lossless_requested(&cfg->rc_cfg) ||
        (aware && !cpi->sf.hl_sf.screen_detection_mode2_fast_detection) || !c || !c(n)) {
        av1_set_screen_content_options(cpi, features);
        return;
    }
    const int64_t area = (int64_t) cpi->unfiltered_source->y_width * cpi->unfiltered_source->y_height;
    if (aware) {
        const int64_t palette = 2 * n[0], elsewhere = 2 * n[1], photo = 2 * n[2];
        features->allow_screen_content_tools = (palette - photo / 16) * AREA * 10 > area;
        features->allow_intrabc = features->allow_screen_content_tools && (elsewhere - photo / 16) * AREA * 12 > area;
        cpi->is_screen_content_type = features->allow_intrabc || (palette * AREA * 15 > area * 4 && elsewhere * AREA * 30 > area);
    } else {
        features->allow_screen_content_tools = n[0] * AREA * 10 > area;
        features->allow_intrabc = features->allow_screen_content_tools && n[1] * AREA * 12 > area;
        cpi->is_screen_content_type = features->allow_intrabc || (n[0] * AREA * 10 > area * 4 && n[1] * AREA * 30 > area);
    }
    cpi->use_screen_content_tools = features->allow_screen_content_tools;
}

/* ---- how lively ---- */

struct scaling {
    const AV1_COMP *cpi;
    int cols;
    double *logs;
};

static void scale_row(void *arg, const int row) {
    const struct scaling *const s = arg;
    const AV1_COMP *const cpi = s->cpi;
    const CommonModeInfoParams *const mi = &cpi->common.mi_params;
    const int stride = cpi->source->y_stride;
    for (int col = 0; col < s->cols; col++) {
        const int index = row * s->cols + col;
        double var = 0.0, count = 0.0;
        for (int r = row * 4; r < mi->mi_rows && r < (row + 1) * 4; r += 2)
            for (int c = col * 4; c < mi->mi_cols && c < (col + 1) * 4; c += 2) {
                struct buf_2d buf = {.buf = cpi->source->y_buffer + r * 4 * (ptrdiff_t) stride + c * 4, .stride = stride};
                var += av1_get_perpixel_variance_facade(cpi, &cpi->td.mb.e_mbd, &buf, BLOCK_8X8, AOM_PLANE_Y);
                count += 1.0;
            }
        var = 67.035434 * (1 - exp(-0.0021489 * (var / count))) + 17.492222;
        cpi->ssim_rdmult_scaling_factors[index] = var;
        s->logs[index] = log(var);
    }
}

void dfv_aom_scaling(AV1_COMP *cpi) {
    const CommonModeInfoParams *const mi = &cpi->common.mi_params;
    const spread_fn go = spread;
    struct scaling s = {cpi, (mi->mi_cols + 3) / 4, NULL};
    const int rows = (mi->mi_rows + 3) / 4, n = rows * s.cols;
    if (go) s.logs = aom_malloc((size_t) n * sizeof(double));
    if (!s.logs) {
        av1_set_mb_ssim_rdmult_scaling(cpi);
        return;
    }
    go(scale_row, &s, rows);
    /* (In libaom's order: the sum of doubles depends on it.) */
    double sum = 0.0;
    for (int i = 0; i < n; i++) sum += s.logs[i];
    aom_free(s.logs);
    sum = exp(sum / (double) n);
    for (int i = 0; i < n; i++) cpi->ssim_rdmult_scaling_factors[i] /= sum;
}

/* ---- one after the other ---- */

struct zero {
    char *p;
    size_t size;
};
enum { PIECE = 1 << 20 };

static void zero_piece(void *arg, const int i) {
    const struct zero *const z = arg;
    const size_t at = (size_t) i * PIECE;
    memset(z->p + at, 0, AOMMIN(z->size - at, PIECE));
}

void dfv_aom_zero(void *p, const size_t size) {
    const spread_fn go = spread;
    struct zero z = {p, size};
    if (go && size > PIECE) go(zero_piece, &z, (int) ((size + PIECE - 1) / PIECE));
    else memset(p, 0, size);
}

struct strengths {
    const int *lev0, *lev1;
    int chosen, blocks, all;
    uint64_t (*const *mse)[TOTAL_STRENGTHS], (*sums)[TOTAL_STRENGTHS];
};
enum { BLOCKS = 256 };

static void strengths_of(void *arg, const int piece) {
    const struct strengths *const s = arg;
    uint64_t sums[TOTAL_STRENGTHS][TOTAL_STRENGTHS] = {{0}};
    for (int i = piece * BLOCKS; i < AOMMIN((piece + 1) * BLOCKS, s->blocks); i++) {
        const uint64_t *const y = s->mse[0][i], *const uv = s->mse[1][i];
        uint64_t best = (uint64_t) 1 << 63;
        for (int g = 0; g < s->chosen; g++) best = AOMMIN(best, y[s->lev0[g]] + uv[s->lev1[g]]);
        for (int j = 0; j < s->all; j++)
            for (int k = 0; k < s->all; k++) sums[j][k] += AOMMIN(best, y[j] + uv[k]);
    }
    for (int j = 0; j < s->all; j++)
        for (int k = 0; k < s->all; k++) __atomic_fetch_add(&s->sums[j][k], sums[j][k], __ATOMIC_RELAXED);
}

int dfv_aom_strengths(const int *lev0, const int *lev1, int chosen, uint64_t (*const *mse)[TOTAL_STRENGTHS], int blocks, int all,
                      uint64_t (*sums)[TOTAL_STRENGTHS]) {
    const spread_fn go = spread;
    struct strengths s = {lev0, lev1, chosen, blocks, all, mse, sums};
    if (!go) return 0;
    go(strengths_of, &s, (blocks + BLOCKS - 1) / BLOCKS);
    return 1;
}

/* ---- coefficients ---- */

#if defined(__SSE2__)
#include <emmintrin.h>
#endif

/* `n` is a multiple of 16. */
void dfv_aom_narrow(int16_t *to, const tran_low_t *from, const int n) {
#if defined(__SSE2__)
    for (int i = 0; i < n; i += 8)
        _mm_storeu_si128((__m128i *) (to + i), _mm_packs_epi32(_mm_loadu_si128((const __m128i *) (from + i)), _mm_loadu_si128((const __m128i *) (from + i + 4))));
#else
    for (int i = 0; i < n; i++) to[i] = (int16_t) clamp(from[i], INT16_MIN, INT16_MAX);
#endif
}

void dfv_aom_widen(tran_low_t *to, const int16_t *from, const int n) {
#if defined(__SSE2__)
    for (int i = 0; i < n; i += 8) {
        const __m128i v = _mm_loadu_si128((const __m128i *) (from + i)), sign = _mm_srai_epi16(v, 15);
        _mm_storeu_si128((__m128i *) (to + i), _mm_unpacklo_epi16(v, sign));
        _mm_storeu_si128((__m128i *) (to + i + 4), _mm_unpackhi_epi16(v, sign));
    }
#else
    for (int i = 0; i < n; i++) to[i] = from[i];
#endif
}

/* ---- AVX2 ---- */

#if HAVE_AVX2
#include <immintrin.h>
#define AVX2 __attribute__((target("avx2")))

/* What libaom found the CPU to have. */
static bool has_avx2(void) { return av1_quantize_fp == av1_quantize_fp_avx2; }

/* a * b >> by, of eight; what is kept of it fits in 32 bits. */
AVX2 static inline __m256i scaled(const __m256i a, const __m256i b, const __m128i by) {
    const __m256i even = _mm256_srl_epi64(_mm256_mul_epi32(a, b), by);
    const __m256i odd = _mm256_srl_epi64(_mm256_mul_epi32(_mm256_srli_epi64(a, 32), _mm256_srli_epi64(b, 32)), by);
    return _mm256_blend_epi32(even, _mm256_slli_epi64(odd, 32), 0xAA);
}

/* The first of a pair for the first coefficient, the second for the rest. */
AVX2 static inline __m256i of_pair(const int first, const int rest) {
    return _mm256_blend_epi32(_mm256_set1_epi32(rest), _mm256_set1_epi32(first), 1);
}

/* quantize_fp_helper_c and, with `more`, aom_quantize_b_helper_c: all but
 * these let the coefficients under `least` (times 32, as the matrices are)
 * be 0. In the order they lie in, the last of the scan's order from `iscan`. */
AVX2 static inline void quantize(const tran_low_t *coeff, const intptr_t n, const int least[2], const int16_t *round, const int16_t *quant,
                                 const int16_t *more, tran_low_t *q, tran_low_t *dq, const int16_t *dequant, uint16_t *eob,
                                 const int16_t *iscan, const qm_val_t *qm, const qm_val_t *iqm, const int log_scale) {
    const __m128i by = _mm_cvtsi32_si128(16 - log_scale + AOM_QM_BITS), scale = _mm_cvtsi32_si128(log_scale);
    const __m256i zero = _mm256_setzero_si256(), half = _mm256_set1_epi32(1 << (AOM_QM_BITS - 1));
    /* (Of 24 bits: more would do no more, and times 255 it fits.) */
    const __m256i most = _mm256_set1_epi32((1 << 23) - 1);
    __m256i last = zero;
    __m256i from = of_pair(least[0] - 1, least[1] - 1);
    __m256i add = of_pair(ROUND_POWER_OF_TWO(round[0], log_scale), ROUND_POWER_OF_TWO(round[1], log_scale));
    __m256i by_q = of_pair(quant[0], quant[1]), by_more = more ? of_pair(more[0], more[1]) : zero, by_dq = of_pair(dequant[0], dequant[1]);
    for (intptr_t i = 0; i < n; i += 8) {
        const __m256i c = _mm256_loadu_si256((const __m256i *) (coeff + i));
        const __m256i wt = _mm256_cvtepu8_epi32(_mm_loadl_epi64((const __m128i *) (qm + i)));
        const __m256i size = _mm256_abs_epi32(c);
        const __m256i in = _mm256_cmpgt_epi32(_mm256_mullo_epi32(_mm256_min_epu32(size, most), wt), from);
        __m256i level = zero, value = zero;
        if (!_mm256_testz_si256(in, in)) {
            const __m256i iwt = _mm256_cvtepu8_epi32(_mm_loadl_epi64((const __m128i *) (iqm + i)));
            const __m256i place = _mm256_cvtepi16_epi32(_mm_loadu_si128((const __m128i *) (iscan + i)));
            const __m256i big = _mm256_mullo_epi32(_mm256_min_epi32(_mm256_add_epi32(size, add), _mm256_set1_epi32(INT16_MAX)), wt);
            if (more) {
                level = scaled(_mm256_add_epi32(scaled(big, by_q, _mm_cvtsi32_si128(16)), big), by_more, by);
            } else {
                level = scaled(big, by_q, by);
            }
            level = _mm256_and_si256(level, in);
            const __m256i step = _mm256_srai_epi32(_mm256_add_epi32(_mm256_mullo_epi32(by_dq, iwt), half), AOM_QM_BITS);
            value = _mm256_sign_epi32(_mm256_sra_epi32(_mm256_mullo_epi32(level, step), scale), c);
            const __m256i none = _mm256_cmpeq_epi32(level, zero);
            last = _mm256_max_epi32(last, _mm256_andnot_si256(none, _mm256_add_epi32(place, _mm256_set1_epi32(1))));
            level = _mm256_sign_epi32(level, c);
        }
        _mm256_storeu_si256((__m256i *) (q + i), level);
        _mm256_storeu_si256((__m256i *) (dq + i), value);
        if (!i) {
            const __m256i rest = _mm256_set1_epi32(1);
            from = _mm256_permutevar8x32_epi32(from, rest);
            add = _mm256_permutevar8x32_epi32(add, rest);
            by_q = _mm256_permutevar8x32_epi32(by_q, rest);
            by_more = _mm256_permutevar8x32_epi32(by_more, rest);
            by_dq = _mm256_permutevar8x32_epi32(by_dq, rest);
        }
    }
    __m128i m = _mm_max_epi32(_mm256_castsi256_si128(last), _mm256_extracti128_si256(last, 1));
    m = _mm_max_epi32(m, _mm_shuffle_epi32(m, 0x4E));
    m = _mm_max_epi32(m, _mm_shuffle_epi32(m, 0xB1));
    *eob = (uint16_t) _mm_cvtsi128_si32(m);
}

AVX2 static void quantize_fp(const tran_low_t *coeff, const intptr_t n, const MACROBLOCK_PLANE *p, tran_low_t *q, tran_low_t *dq, uint16_t *eob,
                             const SCAN_ORDER *order, const QUANT_PARAM *param) {
    const int shift = AOM_QM_BITS - 1 - param->log_scale;
    const int least[2] = {p->dequant_QTX[0] << shift, p->dequant_QTX[1] << shift};
    quantize(coeff, n, least, p->round_fp_QTX, p->quant_fp_QTX, NULL, q, dq, p->dequant_QTX, eob, order->iscan, param->qmatrix, param->iqmatrix,
             param->log_scale);
}

AVX2 static void quantize_b(const tran_low_t *coeff, const intptr_t n, const MACROBLOCK_PLANE *p, tran_low_t *q, tran_low_t *dq, uint16_t *eob,
                            const SCAN_ORDER *order, const QUANT_PARAM *param) {
    const int l = param->log_scale;
    const int least[2] = {ROUND_POWER_OF_TWO(p->zbin_QTX[0], l) << AOM_QM_BITS, ROUND_POWER_OF_TWO(p->zbin_QTX[1], l) << AOM_QM_BITS};
    quantize(coeff, n, least, p->round_QTX, p->quant_QTX, p->quant_shift_QTX, q, dq, p->dequant_QTX, eob, order->iscan, param->qmatrix,
             param->iqmatrix, l);
}

/* How many of 32 rising numbers are under each of eight, by halves. */
AVX2 static inline __m256i place(const __m256i v, const int *t) {
    /* th 15; 7, 23; 3, 11, 19, 27; 1, 5 ... 29; 0, 2 ... 30 */
    __m256i at = _mm256_and_si256(_mm256_cmpgt_epi32(v, _mm256_set1_epi32(t[15])), _mm256_set1_epi32(16));
    const __m256i eighth = _mm256_setr_epi32(t[3], t[11], t[19], t[27], t[7], t[23], 0, 0);
    const __m256i fourth = _mm256_setr_epi32(t[1], t[5], t[9], t[13], t[17], t[21], t[25], t[29]);
    const __m256i low = _mm256_setr_epi32(t[0], t[2], t[4], t[6], t[8], t[10], t[12], t[14]);
    const __m256i high = _mm256_setr_epi32(t[16], t[18], t[20], t[22], t[24], t[26], t[28], t[30]);
    __m256i than = _mm256_permutevar8x32_epi32(eighth, _mm256_add_epi32(_mm256_srli_epi32(at, 4), _mm256_set1_epi32(4)));
    at = _mm256_add_epi32(at, _mm256_and_si256(_mm256_cmpgt_epi32(v, than), _mm256_set1_epi32(8)));
    than = _mm256_permutevar8x32_epi32(eighth, _mm256_srli_epi32(at, 3));
    at = _mm256_add_epi32(at, _mm256_and_si256(_mm256_cmpgt_epi32(v, than), _mm256_set1_epi32(4)));
    than = _mm256_permutevar8x32_epi32(fourth, _mm256_srli_epi32(at, 2));
    at = _mm256_add_epi32(at, _mm256_and_si256(_mm256_cmpgt_epi32(v, than), _mm256_set1_epi32(2)));
    const __m256i half = _mm256_srli_epi32(at, 1);
    than = _mm256_blendv_epi8(_mm256_permutevar8x32_epi32(low, half), _mm256_permutevar8x32_epi32(high, half), _mm256_cmpgt_epi32(half, _mm256_set1_epi32(7)));
    return _mm256_sub_epi32(at, _mm256_cmpgt_epi32(v, than));
}

/* get_hist_bin_idx's. */
static const int BIN_ENDS[32] = {-1334015, -441798, -261605, -183158, -138560, -109331, -88359, -72303, -59392, -48579, -39272,
                                 -30982,   -23445,  -16400,  -9715,   -3194,   3227,    9748,   16433,  23478,  31015,  39305,
                                 48611,    59425,   72336,   88392,   109364,  138593,  183191, 261638, 441831, INT32_MAX};

/* dy / dx of eight, 16 bits behind the point, cut off as C does it. */
AVX2 static inline __m256i ratio(const __m256i dy, const __m256i dx) {
    const __m256i a = _mm256_slli_epi32(dy, 16);
    const __m128i lo = _mm256_cvttpd_epi32(_mm256_div_pd(_mm256_cvtepi32_pd(_mm256_castsi256_si128(a)), _mm256_cvtepi32_pd(_mm256_castsi256_si128(dx))));
    const __m128i hi =
        _mm256_cvttpd_epi32(_mm256_div_pd(_mm256_cvtepi32_pd(_mm256_extracti128_si256(a, 1)), _mm256_cvtepi32_pd(_mm256_extracti128_si256(dx, 1))));
    return _mm256_inserti128_si256(_mm256_castsi128_si256(lo), hi, 1);
}

AVX2 static inline __m256i wide(const uint8_t *p) { return _mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i *) p)); }

/* Sixteen pixels' PixelLevelGradientInfo. */
AVX2 static inline void gradients(const uint8_t *s, const ptrdiff_t stride, PixelLevelGradientInfo *to) {
    const __m256i al = wide(s - stride - 1), a = wide(s - stride), ar = wide(s - stride + 1), l = wide(s - 1), r = wide(s + 1);
    const __m256i bl = wide(s + stride - 1), b = wide(s + stride), br = wide(s + stride + 1);
    const __m256i dx = _mm256_sub_epi16(_mm256_add_epi16(_mm256_add_epi16(ar, br), _mm256_add_epi16(r, r)), _mm256_add_epi16(_mm256_add_epi16(al, bl), _mm256_add_epi16(l, l)));
    const __m256i dy = _mm256_sub_epi16(_mm256_add_epi16(_mm256_add_epi16(bl, br), _mm256_add_epi16(b, b)), _mm256_add_epi16(_mm256_add_epi16(al, ar), _mm256_add_epi16(a, a)));
    const __m256i sum = _mm256_add_epi16(_mm256_abs_epi16(dx), _mm256_abs_epi16(dy));
    for (int half = 0; half < 2; half++) {
        const __m256i x = _mm256_cvtepi16_epi32(half ? _mm256_extracti128_si256(dx, 1) : _mm256_castsi256_si128(dx));
        const __m256i y = _mm256_cvtepi16_epi32(half ? _mm256_extracti128_si256(dy, 1) : _mm256_castsi256_si128(dy));
        const __m256i n = _mm256_cvtepu16_epi32(half ? _mm256_extracti128_si256(sum, 1) : _mm256_castsi256_si128(sum));
        const __m256i flat = _mm256_cmpeq_epi32(x, _mm256_setzero_si256());
        /* (Bin -1 where dx is 0, and true.) */
        const __m256i bin = _mm256_blendv_epi8(place(ratio(y, x), BIN_ENDS), _mm256_set1_epi32(0x1FF), flat);
        _mm256_storeu_si256((__m256i *) (to + 8 * half), _mm256_or_si256(n, _mm256_slli_epi32(bin, 16)));
    }
}

AVX2 static void gradients_of(const uint8_t *src, const ptrdiff_t stride, const int width, const int height, PixelLevelGradientInfo *to) {
    for (int r = 1; r < height - 1; r++)
        for (int c = 1; c < width - 1; c += 16) {
            const int at = AOMMIN(c, width - 17);
            gradients(src + r * stride + at, stride, to + r * width + at);
        }
}
_Static_assert(sizeof(PixelLevelGradientInfo) == 4 && offsetof(PixelLevelGradientInfo, hist_bin_idx) == 2 && offsetof(PixelLevelGradientInfo, is_dx_zero) == 3, "");
#endif

int dfv_aom_quantize_fp(const tran_low_t *coeff, intptr_t n, const MACROBLOCK_PLANE *p, tran_low_t *q, tran_low_t *dq, uint16_t *eob,
                        const SCAN_ORDER *order, const QUANT_PARAM *param) {
#if HAVE_AVX2
    if (has_avx2() && param->qmatrix && param->iqmatrix) {
        quantize_fp(coeff, n, p, q, dq, eob, order, param);
        return 1;
    }
#endif
    return 0;
}

int dfv_aom_quantize_b(const tran_low_t *coeff, intptr_t n, const MACROBLOCK_PLANE *p, tran_low_t *q, tran_low_t *dq, uint16_t *eob,
                       const SCAN_ORDER *order, const QUANT_PARAM *param) {
#if HAVE_AVX2
    if (has_avx2() && param->qmatrix && param->iqmatrix && !param->use_quant_b_adapt) {
        quantize_b(coeff, n, p, q, dq, eob, order, param);
        return 1;
    }
#endif
    return 0;
}

int dfv_aom_gradients(MACROBLOCK *x, BLOCK_SIZE size, PLANE_TYPE plane) {
#if HAVE_AVX2
    const struct macroblockd_plane *const pd = &x->e_mbd.plane[plane];
    const int width = block_size_wide[size] >> pd->subsampling_x, height = block_size_high[size] >> pd->subsampling_y;
    if (has_avx2() && width > 17) {
        gradients_of(x->plane[plane].src.buf, x->plane[plane].src.stride, width, height, x->pixel_gradient_info + plane * MAX_SB_SQUARE);
        return 1;
    }
#endif
    return 0;
}
