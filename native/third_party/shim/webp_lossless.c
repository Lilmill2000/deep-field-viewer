/* libwebp's lossless encoder on several threads
 * (dfv_engine/src/export/webp.rs, PHASE5_DESIGN 5.1).
 *
 * libwebp's own files, included here once more under other names, with these
 * steps of theirs done by as many threads as there are, to the same end:
 *
 *   find_palette      if there are few colours, and apply_palette
 *   count_colours     for the choice of transforms
 *   take_over         the picture is worked on where it is, not in a copy
 *   make_residuals    each tile's best predictor, and what it leaves
 *   transform_colours each tile's best colour transform
 *   fill_hash_chain   where each pixel's colours were before
 *   find_references   what of the picture is said by that; and by matches
 *                     from around each pixel (fill_box), for few colours
 *   share_histograms  which tiles share their codes
 *   join              whose histograms, joined one pair after the other,
 *                     cost least: the pairs of each turn are tried together
 *   store_image       the bits
 *
 * The file is libwebp's, byte for byte (tests/export_webp.rs holds it against
 * WebPEncode). What is copied from libwebp and changed says so; it is under
 * libwebp's licence.
 *
 * vp8l_enc.c calls some of these by names that build_deps.py puts there
 * (DFV_...), which stand for its own functions in libwebp itself. */
#include "mem.h"

#include <stdatomic.h>

/* Every name that these four files give to the outside. */
#define VP8LOptimizeSampling dfv_l_OptimizeSampling
#define VP8LResidualImage dfv_l_ResidualImage
#define VP8LColorSpaceTransform dfv_l_ColorSpaceTransform
#define VP8LDistanceToPlaneCode dfv_l_DistanceToPlaneCode
#define VP8LClearBackwardRefs dfv_l_ClearBackwardRefs
#define VP8LBackwardRefsClear dfv_l_BackwardRefsClear
#define VP8LBackwardRefsInit dfv_l_BackwardRefsInit
#define VP8LRefsCursorInit dfv_l_RefsCursorInit
#define VP8LRefsCursorNextBlock dfv_l_RefsCursorNextBlock
#define VP8LBackwardRefsCursorAdd dfv_l_BackwardRefsCursorAdd
#define VP8LHashChainInit dfv_l_HashChainInit
#define VP8LHashChainClear dfv_l_HashChainClear
#define VP8LHashChainFill dfv_l_HashChainFill
#define VP8LGetBackwardReferences dfv_l_GetBackwardReferences
#define VP8LFreeHistogram dfv_l_FreeHistogram
#define VP8LFreeHistogramSet dfv_l_FreeHistogramSet
#define VP8LHistogramCreate dfv_l_HistogramCreate
#define VP8LHistogramInit dfv_l_HistogramInit
#define VP8LAllocateHistogram dfv_l_AllocateHistogram
#define VP8LAllocateHistogramSet dfv_l_AllocateHistogramSet
#define VP8LHistogramSetClear dfv_l_HistogramSetClear
#define VP8LHistogramStoreRefs dfv_l_HistogramStoreRefs
#define VP8LBitsEntropy dfv_l_BitsEntropy
#define VP8LHistogramEstimateBits dfv_l_HistogramEstimateBits
#define VP8LGetHistoImageSymbols dfv_l_GetHistoImageSymbols
#define VP8LEncodeStream dfv_l_EncodeStream
#define VP8LEncodeImage dfv_l_EncodeImage

#include "src/enc/predictor_enc.c"
/* (Its one long loop asks at every pixel, but passes that on ten times in all.) */
static int go_on(const WebPPicture *pic, int percent, int *percent_so_far);
#define WebPReportProgress go_on
#include "src/enc/backward_references_enc.c"
#undef WebPReportProgress

extern VP8CPUInfo VP8GetCPUInfo;
/* Whether AVX2 is there and may be used; set at the start of each picture. */
static atomic_int has_avx2;
static void combined_entropy(const uint32_t X[], const uint32_t Y[], int length, VP8LBitEntropy *bits, VP8LStreaks *stats);
#define VP8LGetCombinedEntropyUnrefined combined_entropy
#include "src/enc/histogram_enc.c"
#undef VP8LGetCombinedEntropyUnrefined
#include "src/dsp/cpu.h"
#include "src/utils/filters_utils.h"
#include "src/utils/huffman_encode_utils.h"
#include "src/utils/palette.h"

/* ---- threads ---- */

typedef void (*Work)(void *arg, int i);

/* A piece of the references, and the pixel it begins at. */
#define PIECE 4096
typedef struct {
    PixOrCopy *start;
    int n;
    int at;
} Piece;

/* `spread` calls work(arg, i) for every i under n, on `threads` threads, the
 * low ones first, and returns when all are done. A picture's user_data. */
typedef struct {
    void (*spread)(int threads, Work work, void *arg, int n);
    int threads;
    /* Nobody asks for the hash chain a second time. */
    int chain_once;
    unsigned asked;
    /* The references `of`, in pieces. */
    const VP8LBackwardRefs *of;
    Piece *pieces;
    int n;
    int cover; /* the picture has opacity */
} Team;

static Team *team(const WebPPicture *pic) { return (Team *) pic->user_data; }

static void spread(const WebPPicture *pic, Work work, void *arg, int n) {
    if (n > 0) team(pic)->spread(team(pic)->threads, work, arg, n);
}

/* Whether the save is cancelled; then it is the picture's error too. */
static int stopped(const WebPPicture *pic) {
    if (pic->progress_hook(0, pic)) return 0;
    WebPEncodingSetError(pic, VP8_ENC_ERROR_USER_ABORT);
    return 1;
}

static int go_on(const WebPPicture *pic, int percent, int *percent_so_far) {
    if (percent != *percent_so_far) return WebPReportProgress(pic, percent, percent_so_far);
    return ++team(pic)->asked % 4096 != 0 || !stopped(pic);
}

/* The same for a share of the work, which then does nothing: whoever shared
 * it out asks `stopped`. */
static int cancelled(const WebPPicture *pic) { return !pic->progress_hook(0, pic); }

/* `n` of `all` is done of the step that has `range` percent; 0 when it is to stop. */
static int so_far(const WebPPicture *pic, int start, int range, int64_t n, int64_t all, int *percent) {
    return WebPReportProgress(pic, start + (int) (range * n / all), percent);
}

static int no_memory(const WebPPicture *pic) { return WebPEncodingSetError(pic, VP8_ENC_ERROR_OUT_OF_MEMORY); }

/* Work that is worth another thread's while, in pixels. */
#define WORTH (1 << 16)

/* ---- predictors ---- */

#define TILE_HISTOS (kNumPredModes * HISTO_SIZE)

typedef struct {
    const WebPPicture *pic;
    uint32_t *argb;
    int width, height, bits, across;
    uint32_t *modes;
    /* Two batches of tiles: the histograms of one are made while the best
     * predictors of the other are chosen, which goes in order. */
    uint32_t *histos;
    int batch, now, first, last_first, last_n;
    uint32_t accumulated[HISTO_SIZE];
    uint32_t predictors[14];
    /* The residuals, in bands of rows. */
    int bands;
    uint32_t *rows;
} Predict;

/* ComputeResidualsForTile, of a picture that isn't changed on the way
 * (exact, and really without loss). Neighbours have the same residuals often,
 * and each in its own histogram counts without waiting for the other. */
static void tile_histos(const Predict *const p, int tile, uint32_t *const histos) {
    const int x0 = tile % p->across << p->bits, y0 = tile / p->across << p->bits;
    const int w = GetMin(1 << p->bits, p->width - x0), y1 = GetMin(y0 + (1 << p->bits), p->height);
    memset(histos, 0, TILE_HISTOS * sizeof(*histos));
    for (int mode = 0; mode < kNumPredModes; mode++) {
        uint32_t *const even = histos + mode * HISTO_SIZE;
        uint32_t odd[HISTO_SIZE] = { 0 };
        for (int y = y0; y < y1; y++) {
            uint32_t residuals[1 << MAX_TRANSFORM_BITS];
            const uint32_t *const row = p->argb + (size_t) y * p->width;
            PredictBatch(mode, x0, y, w, row, y ? row - p->width : NULL, residuals);
            int x = 0;
            for (; x + 1 < w; x += 2) {
                UpdateHisto(even, residuals[x]);
                UpdateHisto(odd, residuals[x + 1]);
            }
            if (x < w) UpdateHisto(even, residuals[x]);
        }
        VP8LAddVectorEq(odd, even, HISTO_SIZE);
    }
}

static void predict_work(void *arg, int i) {
    Predict *const p = (Predict *) arg;
    const int batch = p->batch;
    if (i > 0) {
        tile_histos(p, p->first + i - 1, p->histos + (size_t) (p->now * batch + i - 1) * TILE_HISTOS);
        return;
    }
    for (int k = 0; k < p->last_n; k++) {
        const int tile = p->last_first + k;
        GetBestPredictorForTile(p->histos + (size_t) ((1 - p->now) * batch + k) * TILE_HISTOS, 0, tile % p->across, tile / p->across,
                                p->across, p->accumulated, &p->modes, p->predictors);
    }
}

static int band_begins(const Predict *const p, int band) { return (int) ((int64_t) p->height * band / p->bands); }

/* CopyImageWithPrediction. A row is made from itself and the one above, so
 * a band goes from its last row up; `rows` has what was above its first. */
static void residual_work(void *arg, int band) {
    const Predict *const p = (const Predict *) arg;
    const int width = p->width, y0 = band_begins(p, band);
    uint32_t *const above = p->rows + (size_t) band * 2 * (width + 1), *const out = above + width + 1;
    for (int y = band_begins(p, band + 1) - 1; y >= y0; y--) {
        uint32_t *const row = p->argb + (size_t) y * width;
        const uint32_t *const upper = y > y0 ? row - width : y ? above : NULL;
        const uint32_t *const modes = p->modes + (size_t) (y >> p->bits) * p->across;
        for (int x = 0; x < width; x += 1 << p->bits)
            PredictBatch(modes[x >> p->bits] >> 8 & 0xff, x, y, GetMin(1 << p->bits, width - x), row, upper, out + x);
        memcpy(row, out, width * sizeof(*row));
    }
}

static int make_residuals(int width, int height, int min_bits, int max_bits, int low_effort, uint32_t *const argb,
                          uint32_t *const argb_scratch, uint32_t *const image, int near_lossless, int exact, int subtract_green,
                          const WebPPicture *const pic, int percent_range, int *const percent, int *const best_bits) {
    if (low_effort || min_bits != max_bits || !exact || VP8LNearLosslessBits(near_lossless) != 0) {
        return dfv_l_ResidualImage(width, height, min_bits, max_bits, low_effort, argb, argb_scratch, image, near_lossless, exact,
                                   subtract_green, pic, percent_range, percent, best_bits);
    }
    const int percent_start = *percent, across = VP8LSubSampleSize(width, min_bits);
    const int tiles = across * VP8LSubSampleSize(height, min_bits), threads = team(pic)->threads;
    const int batch = GetMin(threads * 4, tiles);
    Predict p = { .pic = pic, .argb = argb, .width = width, .height = height, .bits = min_bits, .across = across, .modes = image, .batch = batch };
    p.histos = (uint32_t *) WebPSafeMalloc(2 * batch, TILE_HISTOS * sizeof(*p.histos));
    if (p.histos == NULL) return no_memory(pic);
    int ok = 1;
    for (; ok && p.last_first + p.last_n < tiles; p.now = 1 - p.now) {
        const int n = GetMin(batch, tiles - p.first);
        spread(pic, predict_work, &p, 1 + n);
        p.last_first = p.first;
        p.last_n = n;
        p.first += n;
        ok = !stopped(pic) && so_far(pic, percent_start, percent_range, p.first, tiles, percent);
    }
    if (ok) predict_work(&p, 0);
    WebPSafeFree(p.histos);
    if (!ok) return 0;
    *best_bits = min_bits;
    dfv_l_OptimizeSampling(image, width, height, min_bits, MAX_TRANSFORM_BITS, best_bits);

    p.bits = *best_bits;
    p.across = VP8LSubSampleSize(width, p.bits);
    p.bands = GetMax(1, GetMin(threads, GetMin(height, width * height / WORTH)));
    p.rows = (uint32_t *) WebPSafeMalloc(2 * p.bands, (width + 1) * sizeof(*p.rows));
    if (p.rows == NULL) return no_memory(pic);
    for (int band = 1; band < p.bands; band++) {
        /* (With the pixel after the row, the first of the next.) */
        memcpy(p.rows + (size_t) band * 2 * (width + 1), argb + (size_t) (band_begins(&p, band) - 1) * width, (width + 1) * sizeof(*argb));
    }
    spread(pic, residual_work, &p, p.bands);
    WebPSafeFree(p.rows);
    return WebPReportProgress(pic, percent_start + percent_range, percent) && !stopped(pic);
}

/* ---- colour transform ---- */

/* VP8LColorSpaceTransform chooses each tile's transform by the histograms of
 * all tiles before it. Nearly the same is found by those of the tiles before
 * a while ago: a tile is searched with them first, side by side with others,
 * and what that took is kept, the histogram of each transform it tried. Then
 * the true search has little to do. */
#define TRIES 9

typedef struct {
    int n[2];
    int tried[2][TRIES];
    uint32_t histos[2][TRIES][256];
    VP8LMultipliers best;
    /* With `best`, the reds and blues that count, but for those of pixels
     * with neighbours in other tiles. */
    uint32_t inner[2][256];
} Tried;

enum { REDS, BLUES };

typedef struct {
    uint32_t *argb, *image;
    int width, height, bits, across;
    /* The histograms so far, and as they were a batch ago. */
    uint32_t all[2][256], old[2][256];
    VP8LMultipliers left, old_left;
    Tried *tried;
    int batch, now, first, last_first, last_n;
} Transforms;

typedef struct {
    uint32_t *argb;
    int x, y, w, h;
} Tile;

static Tile tile_at(const Transforms *const p, int i) {
    const int x = i % p->across << p->bits, y = i / p->across << p->bits;
    const Tile t = { p->argb + (size_t) y * p->width + x, x, y, GetMin(1 << p->bits, p->width - x), GetMin(1 << p->bits, p->height - y) };
    return t;
}

/* The tile's reds or blues with the transform `code`: green to red; or green
 * to blue, and red to blue above it. */
static const uint32_t *histo_of(const Transforms *const p, const Tile *const tile, Tried *const t, int which, int code) {
    for (int i = 0; i < t->n[which]; i++) {
        if (t->tried[which][i] == code) return t->histos[which][i];
    }
    const int i = t->n[which] < TRIES ? t->n[which]++ : TRIES - 1;
    uint32_t *const histo = t->histos[which][i];
    t->tried[which][i] = code;
    memset(histo, 0, sizeof(t->histos[which][i]));
    if (which == REDS) {
        VP8LCollectColorRedTransforms(tile->argb, p->width, tile->w, tile->h, code, histo);
    } else {
        VP8LCollectColorBlueTransforms(tile->argb, p->width, tile->w, tile->h, (int8_t) code, code >> 8, histo);
    }
    return histo;
}

/* GetBestColorTransformForTile for a quality under 25 (from libwebp, which
 * makes the histograms where it needs them). */
static VP8LMultipliers search(const Transforms *const p, const Tile *const tile, Tried *const t, VP8LMultipliers left, VP8LMultipliers above,
                              const uint32_t all[2][256]) {
    static const int8_t offset[8][2] = { { 0, -1 }, { 0, 1 }, { -1, 0 }, { 1, 0 }, { -1, -1 }, { -1, 1 }, { 1, -1 }, { 1, 1 } };
    const int64_t like = 3ll << LOG_2_PRECISION_BITS;
    VP8LMultipliers best;
    int64_t least = WEBP_INT64_MAX;
    int red = 0;
    for (int i = -1; i < 8; i++) {
        /* 0; then less and more by 32, by 16, by 8 and by 4. */
        const int cur = i < 0 ? 0 : red + (i % 2 ? 1 : -1) * (32 >> i / 2);
        int64_t cost = PredictionCostCrossColor(all[REDS], histo_of(p, tile, t, REDS, cur));
        cost -= like * (((uint8_t) cur == left.green_to_red) + ((uint8_t) cur == above.green_to_red) + (cur == 0));
        if (cost < least) {
            least = cost;
            red = cur;
        }
    }
    int green_blue = 0, red_blue = 0;
    least = WEBP_INT64_MAX;
    for (int i = -1; i < 8; i++) {
        const int g = i < 0 ? 0 : offset[i][0] * 16 + green_blue, r = i < 0 ? 0 : offset[i][1] * 16 + red_blue;
        int64_t cost = PredictionCostCrossColor(all[BLUES], histo_of(p, tile, t, BLUES, r * 256 + (uint8_t) g));
        cost -= like * (((uint8_t) g == left.green_to_blue) + ((uint8_t) g == above.green_to_blue) + ((uint8_t) r == left.red_to_blue) +
                        ((uint8_t) r == above.red_to_blue) + (g == 0) + (r == 0));
        if (cost < least) {
            least = cost;
            green_blue = g;
            red_blue = r;
        }
    }
    best.green_to_red = red & 0xff;
    best.green_to_blue = green_blue & 0xff;
    best.red_to_blue = red_blue & 0xff;
    return best;
}

/* Whether backward references deal with the pixel at `at`. */
static WEBP_INLINE int repeated(const uint32_t *const at, int width) {
    return (at[0] == at[-2] && at[0] == at[-1]) || (at[-2] == at[-width - 2] && at[-1] == at[-width - 1] && at[0] == at[-width]);
}

/* (Pixels of one tile are the same before a transform if they are after.) */
static void count_inner(const Transforms *const p, const Tile *const tile, Tried *const t) {
    memset(t->inner, 0, sizeof(t->inner));
    for (int y = 1; y < tile->h; y++) {
        uint32_t after[1 << MAX_TRANSFORM_BITS];
        const uint32_t *const row = tile->argb + (size_t) y * p->width;
        memcpy(after, row, tile->w * sizeof(*row));
        VP8LTransformColor(&t->best, after, tile->w);
        for (int x = 2; x < tile->w; x++) {
            if (repeated(row + x, p->width)) continue;
            ++t->inner[REDS][after[x] >> 16 & 0xff];
            ++t->inner[BLUES][after[x] & 0xff];
        }
    }
}

static int same_transform(VP8LMultipliers a, VP8LMultipliers b) {
    return a.green_to_red == b.green_to_red && a.green_to_blue == b.green_to_blue && a.red_to_blue == b.red_to_blue;
}

static void transform_work(void *arg, int i) {
    Transforms *const p = (Transforms *) arg;
    if (i > 0) {
        Tried *const t = p->tried + p->now * p->batch + i - 1;
        const Tile tile = tile_at(p, p->first + i - 1);
        t->n[REDS] = t->n[BLUES] = 0;
        t->best = search(p, &tile, t, p->old_left, p->old_left, p->old);
        count_inner(p, &tile, t);
        return;
    }
    for (int k = 0; k < p->last_n; k++) {
        const int at = p->last_first + k, width = p->width;
        Tried *const t = p->tried + (1 - p->now) * p->batch + k;
        const Tile tile = tile_at(p, at);
        VP8LMultipliers above;
        MultipliersClear(&above);
        if (at >= p->across) ColorCodeToMultipliers(p->image[at - p->across], &above);
        p->left = search(p, &tile, t, p->left, above, p->all);
        p->image[at] = MultipliersToColorCode(&p->left);
        if (!same_transform(p->left, t->best)) {
            t->best = p->left;
            count_inner(p, &tile, t);
        }
        CopyTileWithColorTransform(width, p->height, tile.x, tile.y, 1 << p->bits, p->left, p->argb);
        for (int y = 0; y < tile.h; y++) {
            for (int x = 0; x < (y ? GetMin(2, tile.w) : tile.w); x++) {
                const uint32_t *const pix = tile.argb + (size_t) y * width + x;
                const size_t ix = pix - p->argb;
                if (ix >= 2 && pix[0] == pix[-2] && pix[0] == pix[-1]) continue;
                if (ix >= (size_t) width + 2 && repeated(pix, width)) continue;
                ++p->all[REDS][pix[0] >> 16 & 0xff];
                ++p->all[BLUES][pix[0] & 0xff];
            }
        }
        VP8LAddVectorEq(t->inner[0], p->all[0], 2 * 256);
    }
}

static int transform_colours(int width, int height, int bits, int quality, uint32_t *const argb, uint32_t *image, const WebPPicture *const pic,
                             int percent_range, int *const percent, int *const best_bits) {
    const int threads = team(pic)->threads, percent_start = *percent;
    if (threads == 1 || quality >= 25) {
        return dfv_l_ColorSpaceTransform(width, height, bits, quality, argb, image, pic, percent_range, percent, best_bits);
    }
    Transforms p = { .argb = argb, .image = image, .width = width, .height = height, .bits = bits, .across = VP8LSubSampleSize(width, bits) };
    const int tiles = p.across * VP8LSubSampleSize(height, bits);
    p.batch = GetMin(threads * 4, tiles);
    p.tried = (Tried *) WebPSafeMalloc(2 * p.batch, sizeof(*p.tried));
    if (p.tried == NULL) return no_memory(pic);
    int ok = 1;
    for (; ok && p.last_first + p.last_n < tiles; p.now = 1 - p.now) {
        const int n = GetMin(p.batch, tiles - p.first);
        memcpy(p.old, p.all, sizeof(p.old));
        p.old_left = p.left;
        spread(pic, transform_work, &p, 1 + n);
        p.last_first = p.first;
        p.last_n = n;
        p.first += n;
        ok = !stopped(pic) && so_far(pic, percent_start, percent_range, p.first, tiles, percent);
    }
    if (ok) transform_work(&p, 0);
    WebPSafeFree(p.tried);
    if (!ok) return 0;
    dfv_l_OptimizeSampling(image, width, height, bits, MAX_TRANSFORM_BITS, best_bits);
    return WebPReportProgress(pic, percent_start + percent_range, percent) && !stopped(pic);
}

/* ---- hash chain ---- */

/* A match on its way to the left (VP8LHashChainFill's inner loop). */
typedef struct {
    int base;       /* where the next one is written */
    int going;      /* ... and it is this match; else it is looked for */
    int length;
    uint32_t distance;
    uint32_t furthest;
} Match;

#define SEGMENT (1 << 16)

/* The positions above `low` up to `high`, matched as if a match were looked
 * for at `high`; `fresh` has a bit for each where one was. */
typedef struct {
    int low, high;
    Match end;
    uint32_t matches[SEGMENT];
    uint8_t fresh[SEGMENT / 8];
} Segment;

typedef struct {
    const WebPPicture *pic;
    const uint32_t *argb;
    int32_t *chain;
    int size, width, window, iterations;
    /* The links, in parts: each with the last place of every hash, and the
     * first, whose link is in a part before. */
    int parts;
    int begins[17];
    int32_t *tables;
    /* The matches, from the end: `n` segments at a time. */
    Segment *segments;
    int n, now, last_n, high;
    Match match;
    int stop;
} Hash;

static int link_pixel(int32_t *const chain, int32_t *const last, int32_t *const first, uint32_t hash, int pos) {
    const int32_t before = last[hash];
    chain[pos] = before;
    if (before < 0) first[hash] = pos;
    last[hash] = pos;
    return pos + 1;
}

static void link_work(void *arg, int part) {
    Hash *const h = (Hash *) arg;
    const uint32_t *const argb = h->argb;
    int32_t *const chain = h->chain, *const last = h->tables + (size_t) part * 2 * HASH_SIZE, *const first = last + HASH_SIZE;
    const int size = h->size, end = GetMin(h->begins[part + 1], size - 2);
    int pos = h->begins[part], look = pos;
    memset(last, 0xff, 2 * HASH_SIZE * sizeof(*last));
    if (pos >= end) return;
    /* (From libwebp, but for the tables.) */
    int same = argb[pos] == argb[pos + 1];
    while (pos < end) {
        const int same_next = argb[pos + 1] == argb[pos + 2];
        if (same && same_next) {
            uint32_t tmp[2] = { argb[pos], 1 };
            uint32_t len = 1;
            while (pos + (int) len + 2 < size && argb[pos + len + 2] == argb[pos]) ++len;
            if (len > MAX_LENGTH) {
                memset(chain + pos, 0xff, (len - MAX_LENGTH) * sizeof(*chain));
                pos += len - MAX_LENGTH;
                len = MAX_LENGTH;
            }
            while (len) {
                tmp[1] = len--;
                pos = link_pixel(chain, last, first, GetPixPairHash64(tmp), pos);
            }
            same = 0;
        } else {
            pos = link_pixel(chain, last, first, GetPixPairHash64(argb + pos), pos);
            same = same_next;
        }
        if (pos - look >= 1 << 20) {
            look = pos;
            if (!h->pic->progress_hook(0, h->pic)) return;
        }
    }
}

/* The best match at m->base (from libwebp). */
static void look_for(const Hash *const h, Match *const m) {
    const int base = m->base, max_len = MaxFindCopyLength(h->size - 1 - base);
    const int length_max = max_len < 256 ? max_len : 256, min_pos = base > h->window ? base - h->window : 0;
    const uint32_t *const argb = h->argb, *const start = argb + base;
    int iter = h->iterations, best = 0, pos = h->chain[base];
    uint32_t distance = 0;
    if (base >= h->width) {
        const int length = FindMatchLength(start - h->width, start, best, max_len);
        if (length > best) {
            best = length;
            distance = h->width;
        }
        --iter;
    }
    const int length = FindMatchLength(start - 1, start, best, max_len);
    if (length > best) {
        best = length;
        distance = 1;
    }
    --iter;
    if (best == MAX_LENGTH) pos = min_pos - 1;
    uint32_t best_argb = start[best];
    for (; pos >= min_pos && --iter; pos = h->chain[pos]) {
        if (argb[pos + best] != best_argb) continue;
        const int length = VP8LVectorMismatch(argb + pos, start, max_len);
        if (best < length) {
            best = length;
            distance = base - pos;
            best_argb = start[best];
            if (best >= length_max) break;
        }
    }
    m->length = best;
    m->distance = distance;
    m->furthest = base;
}

/* A match, and how far it goes on to the left, though not to `low`; written
 * to `to`, whose first is `from`'s (from libwebp). */
static void match_on(const Hash *const h, Match *const m, int low, uint32_t *const to, int from) {
    const uint32_t *const argb = h->argb;
    if (!m->going) look_for(h, m);
    m->going = 0;
    for (;;) {
        to[m->base - from] = m->distance << MAX_LENGTH_BITS | (uint32_t) m->length;
        const uint32_t base = --m->base;
        if (m->distance == 0 || base == 0) return;
        if (base < m->distance || argb[base - m->distance] != argb[base]) return;
        if (m->length == MAX_LENGTH && m->distance != 1 && base + MAX_LENGTH < m->furthest) return;
        if (m->length < MAX_LENGTH) {
            ++m->length;
            m->furthest = base;
        }
        if ((int) base == low) {
            m->going = 1;
            return;
        }
    }
}

static void match_work(void *arg, int i) {
    Hash *const h = (Hash *) arg;
    if (i > 0) {
        Segment *const s = h->segments + h->now * h->n + i - 1;
        s->high = h->high - (i - 1) * SEGMENT;
        s->low = GetMax(0, s->high - SEGMENT);
        memset(s->fresh, 0, sizeof(s->fresh));
        Match m = { .base = s->high };
        while (m.base > s->low) {
            const int at = m.base - s->low - 1;
            s->fresh[at >> 3] |= 1 << (at & 7);
            match_on(h, &m, s->low, s->matches, s->low + 1);
        }
        s->end = m;
        return;
    }
    /* Each segment of the batch before is right from the first place on
     * where a match was looked for in truth and in it. (The links it is made
     * from are where the matches go, so until then they stay there.) */
    for (int k = 0; k < h->last_n; k++) {
        const Segment *const s = h->segments + (1 - h->now) * h->n + k;
        while (h->match.base > s->low) {
            const int at = h->match.base - s->low - 1;
            if (!h->match.going && s->fresh[at >> 3] >> (at & 7) & 1) {
                memcpy(h->chain + s->low + 1, s->matches, (at + 1) * sizeof(*s->matches));
                h->match = s->end;
                break;
            }
            match_on(h, &h->match, s->low, (uint32_t *) h->chain, 0);
        }
    }
}

static int fill_hash_chain(VP8LHashChain *const p, int quality, const uint32_t *const argb, int width, int height, int low_effort,
                      const WebPPicture *const pic, int percent_range, int *const percent) {
    const int size = width * height, threads = team(pic)->threads, percent_start = *percent;
    if (size > p->size) return no_memory(pic);
    if (low_effort || size < 2 * SEGMENT || threads == 1) return dfv_l_HashChainFill(p, quality, argb, width, height, low_effort, pic, percent_range, percent);
    Hash h = { .pic = pic, .argb = argb, .chain = (int32_t *) p->offset_length, .size = size, .width = width,
               .window = GetWindowSizeForHashChain(quality, width), .iterations = GetMaxItersForQuality(quality) };

    /* A part begins where a colour does: what is before it is then nothing
     * to it but the places of the hashes. */
    h.parts = GetMax(1, GetMin(GetMin(threads, 16), size >> 20));
    for (int k = 1; k <= h.parts; k++) {
        int at = GetMax((int) ((int64_t) size * k / h.parts), h.begins[k - 1]);
        while (k < h.parts && at < size && argb[at - 1] == argb[at]) at++;
        h.begins[k] = at;
    }
    h.tables = (int32_t *) WebPSafeMalloc(2 * h.parts, HASH_SIZE * sizeof(*h.tables));
    if (h.tables == NULL) return no_memory(pic);
    spread(pic, link_work, &h, h.parts);
    int32_t *const all = h.tables;
    if (!stopped(pic)) {
        for (int k = 1; k < h.parts; k++) {
            const int32_t *const last = h.tables + (size_t) k * 2 * HASH_SIZE, *const first = last + HASH_SIZE;
            for (int hash = 0; hash < HASH_SIZE; hash++) {
                if (last[hash] < 0) continue;
                h.chain[first[hash]] = all[hash];
                all[hash] = last[hash];
            }
        }
        h.chain[size - 2] = all[GetPixPairHash64(argb + size - 2)];
    }
    WebPSafeFree(h.tables);
    if (pic->error_code != VP8_ENC_OK) return 0;

    h.chain[0] = h.chain[size - 1] = 0;
    h.n = GetMin(threads * 2, 1 + (size - 3) / SEGMENT);
    h.segments = (Segment *) WebPSafeMalloc(2 * h.n, sizeof(*h.segments));
    if (h.segments == NULL) return no_memory(pic);
    h.match.base = h.high = size - 2;
    for (; h.high > 0; h.now = 1 - h.now) {
        const int n = GetMin(h.n, 1 + (h.high - 1) / SEGMENT);
        spread(pic, match_work, &h, 1 + n);
        h.last_n = n;
        h.high -= n * SEGMENT;
        if (stopped(pic) || !so_far(pic, percent_start, percent_range, size - GetMax(h.high, 0), size, percent)) break;
    }
    if (pic->error_code == VP8_ENC_OK) match_work(&h, 0);
    WebPSafeFree(h.segments);
    return pic->error_code == VP8_ENC_OK && WebPReportProgress(pic, percent_start + percent_range, percent);
}

/* ---- backward references ---- */

static void forget_pieces(Team *const t) {
    WebPSafeFree(t->pieces);
    t->pieces = NULL;
    t->of = NULL;
    t->n = 0;
}

static void measure_work(void *arg, int i) {
    Piece *const p = ((Team *) arg)->pieces + i;
    int at = 0;
    for (int k = 0; k < p->n; k++) at += PixOrCopyLength(p->start + k);
    p->at = at;
}

/* `refs` cut up in the team's pieces. */
static int cut_up(const WebPPicture *const pic, const VP8LBackwardRefs *const refs) {
    Team *const t = team(pic);
    if (t->of == refs) return 1;
    forget_pieces(t);
    int n = 0;
    for (const PixOrCopyBlock *b = refs->refs; b != NULL; b = b->next) n += (b->size + PIECE - 1) / PIECE;
    t->pieces = (Piece *) WebPSafeMalloc(GetMax(n, 1), sizeof(*t->pieces));
    if (t->pieces == NULL) return no_memory(pic);
    for (const PixOrCopyBlock *b = refs->refs; b != NULL; b = b->next) {
        for (int k = 0; k < b->size; k += PIECE) t->pieces[t->n++] = (Piece) { b->start + k, GetMin(PIECE, b->size - k), 0 };
    }
    spread(pic, measure_work, t, n);
    int at = 0;
    for (int i = 0; i < n; i++) {
        const int size = t->pieces[i].at;
        t->pieces[i].at = at;
        at += size;
    }
    t->of = refs;
    return 1;
}

/* The two ways to go through a picture: by the matches of the hash chain, or
 * by those alone with the pixel before and the one above. From any pixel on
 * each goes one way, so that a part can begin with the pixels before it: soon
 * it is where one that began with the picture would be. */
enum { MATCHES, RUNS };
#define PARTS 32
#define RUN_IN (2 * MAX_LENGTH)

typedef struct {
    const WebPPicture *pic;
    int width, size, parts;
    const uint32_t *argb;
    const VP8LHashChain *chain;
    /* Of every way and part: where it begins and ends, how many references it
     * has, and their histogram. */
    int begins[2][PARTS], ends[2][PARTS], n[2][PARTS];
    VP8LHistogram *counts[2][PARTS];
    int best;
    PixOrCopyBlock *blocks[PARTS];
} Ways;

static int part_begins(const Ways *const w, int part) { return (int) ((int64_t) w->size * part / w->parts); }

/* BackwardReferencesLz77 and BackwardReferencesRle without a colour cache,
 * from pixel `i` until past `end`; returns where that is. Counted in `histo`,
 * or put `to` a place with the distance as BackwardReferences2DLocality has
 * it, or only gone through. */
static WEBP_INLINE int go(const Ways *const w, int way, int i, int end, VP8LHistogram *const histo, PixOrCopy *to, int *const n) {
    const uint32_t *const argb = w->argb;
    const int size = w->size, width = w->width;
    int count = 0;
    while (i < end) {
        int offset = 0, length = 1;
        if (way == RUNS) {
            const int max_len = MaxFindCopyLength(size - i);
            const int run = i == 0 ? 0 : FindMatchLength(argb + i, argb + i - 1, 0, max_len);
            const int above = i < width ? 0 : FindMatchLength(argb + i, argb + i - width, 0, max_len);
            if (run >= above && run >= MIN_LENGTH) {
                offset = 1;
                length = run;
            } else if (above >= MIN_LENGTH) {
                offset = width;
                length = above;
            }
        } else {
            int found;
            VP8LHashChainFindCopy(w->chain, i, &offset, &found);
            if (found >= MIN_LENGTH) {
                /* Up to where the next one is best to begin. */
                const int last = i + found >= size ? size - 1 : i + found;
                int furthest = 0;
                length = found;
                for (int j = i + 1; j <= last; j++) {
                    const int next = VP8LHashChainFindLength(w->chain, j), reach = j + (next >= MIN_LENGTH ? next : 1);
                    if (reach > furthest) {
                        length = j - i;
                        furthest = reach;
                        if (furthest >= size) break;
                    }
                }
            }
        }
        if (histo != NULL || to != NULL) {
            const PixOrCopy v = length == 1 ? PixOrCopyCreateLiteral(argb[i])
                                            : PixOrCopyCreateCopy(to != NULL ? VP8LDistanceToPlaneCode(width, offset) : offset, length);
            if (to != NULL) {
                to[count] = v;
            } else {
                HistogramAddSinglePixOrCopy(histo, &v, NULL, 0);
            }
        }
        count++;
        i += length;
    }
    if (n != NULL) *n = count;
    return i;
}

/* A part's count of one way, from `begin`. */
static void count_part(Ways *const w, int way, int part, int begin) {
    VP8LHistogram *const histo = w->counts[way][part];
    dfv_l_HistogramInit(histo, 0, 1);
    w->begins[way][part] = begin;
    /* (Each its own copy of the loop.) */
    const int end = part_begins(w, part + 1);
    w->ends[way][part] =
        way == RUNS ? go(w, RUNS, begin, end, histo, NULL, &w->n[way][part]) : go(w, MATCHES, begin, end, histo, NULL, &w->n[way][part]);
}

static void count_work(void *arg, int i) {
    Ways *const w = (Ways *) arg;
    if (cancelled(w->pic)) return;
    const int way = i % 2, part = i / 2, begin = part_begins(w, part), from = GetMax(0, begin - RUN_IN);
    const int at = part == 0 ? 0 : way == RUNS ? go(w, RUNS, from, begin, NULL, NULL, NULL) : go(w, MATCHES, from, begin, NULL, NULL, NULL);
    count_part(w, way, part, at);
}

static void count_matches_work(void *arg, int part) { count_work(arg, 2 * part + MATCHES); }

static void put_work(void *arg, int part) {
    Ways *const w = (Ways *) arg;
    if (cancelled(w->pic)) return;
    PixOrCopyBlock *const b = w->blocks[part];
    const int begin = w->begins[w->best][part], end = part_begins(w, part + 1);
    b->start = (PixOrCopy *) (b + 1);
    if (w->best == RUNS) {
        go(w, RUNS, begin, end, NULL, b->start, &b->size);
    } else {
        go(w, MATCHES, begin, end, NULL, b->start, &b->size);
    }
}

/* BackwardReferencesLz77Box's hash chain: the longest match among the places
 * around each pixel. What is found for a pixel only depends on what was found
 * for the one before, so that parts can do as in Ways; where one was wrong at
 * its start it is put right up to where it wasn't. */
#define BOX_PARTS 64

typedef struct {
    const WebPPicture *pic;
    const uint32_t *argb;
    int size, parts;
    const VP8LHashChain *best;
    uint32_t *chain;
    /* How often each pixel is there again at once. */
    uint16_t *again;
    int near[WINDOW_OFFSETS_SIZE_MAX], n_near;
    /* Those that reach what the pixel before had out of reach. */
    int new[WINDOW_OFFSETS_SIZE_MAX], n_new;
} Box;

static int box_begins(const Box *const b, int part) { return (int) ((int64_t) b->size * part / b->parts); }

/* (`before` is what it said of the pixel before; 0 if nothing.) */
static uint32_t box_at(const Box *const b, int i, uint32_t before) {
    const uint32_t *const argb = b->argb;
    int length = VP8LHashChainFindLength(b->best, i), offset = 0;
    if (length >= MAX_LENGTH) {
        offset = VP8LHashChainFindOffset(b->best, i);
        for (int k = 0; k < b->n_near; k++) {
            if (offset == b->near[k]) return (uint32_t) offset << MAX_LENGTH_BITS | (uint32_t) length;
        }
    }
    const int last = before & ((1 << MAX_LENGTH_BITS) - 1), use_last = last > 1 && last < MAX_LENGTH;
    const int *const near = use_last ? b->new : b->near;
    length = use_last ? last - 1 : 0;
    offset = use_last ? (int) (before >> MAX_LENGTH_BITS) : 0;
    for (int k = 0; k < (use_last ? b->n_new : b->n_near); k++) {
        int found = 0, here = i, there = i - near[k];
        if (there < 0 || argb[there] != argb[i]) continue;
        do {
            const int again_there = b->again[there], again_here = b->again[here];
            if (again_there != again_here) {
                found += GetMin(again_there, again_here);
                break;
            }
            found += again_there;
            there += again_there;
            here += again_there;
        } while (found <= MAX_LENGTH && here < b->size && argb[there] == argb[here]);
        if (length < found) {
            offset = near[k];
            length = GetMin(found, MAX_LENGTH);
            if (length == MAX_LENGTH) break;
        }
    }
    return length <= MIN_LENGTH ? 0 : (uint32_t) offset << MAX_LENGTH_BITS | (uint32_t) length;
}

static void again_work(void *arg, int part) {
    const Box *const b = (const Box *) arg;
    if (cancelled(b->pic)) return;
    const int end = box_begins(b, part + 1);
    b->again[end - 1] = 1;
    for (int i = end - 2; i >= box_begins(b, part); i--) {
        b->again[i] = b->argb[i] == b->argb[i + 1] ? b->again[i + 1] + (b->again[i + 1] != MAX_LENGTH) : 1;
    }
}

static void box_work(void *arg, int part) {
    const Box *const b = (const Box *) arg;
    if (cancelled(b->pic)) return;
    const int begin = GetMax(1, box_begins(b, part)), end = box_begins(b, part + 1);
    uint32_t before = 0;
    for (int i = GetMax(1, begin - RUN_IN); i < begin; i++) before = box_at(b, i, before);
    for (int i = begin; i < end; i++) b->chain[i] = before = box_at(b, i, before);
}

static int fill_box(const WebPPicture *const pic, int width, int height, const uint32_t *const argb, const VP8LHashChain *const best,
                    VP8LHashChain *const chain) {
    const int size = width * height;
    Box b = { .pic = pic, .argb = argb, .size = size, .best = best, .chain = chain->offset_length };
    b.parts = GetMin(GetMax(team(pic)->threads, size >> 19), GetMin(BOX_PARTS, size / WORTH));
    /* (From libwebp.) */
    int around[WINDOW_OFFSETS_SIZE_MAX] = { 0 };
    for (int y = 0; y <= 6; y++) {
        for (int x = -6; x <= 6; x++) {
            const int offset = y * width + x;
            if (offset <= 0) continue;
            const int code = VP8LDistanceToPlaneCode(width, offset) - 1;
            if (code < WINDOW_OFFSETS_SIZE_MAX) around[code] = offset;
        }
    }
    for (int i = 0; i < WINDOW_OFFSETS_SIZE_MAX; i++) {
        if (around[i] != 0) b.near[b.n_near++] = around[i];
    }
    for (int i = 0; i < b.n_near; i++) {
        int reached = 0;
        for (int k = 0; k < b.n_near && !reached; k++) reached = b.near[i] == b.near[k] + 1;
        if (!reached) b.new[b.n_new++] = b.near[i];
    }

    b.again = (uint16_t *) WebPSafeMalloc(size, sizeof(*b.again));
    if (b.again == NULL) return no_memory(pic);
    spread(pic, again_work, &b, b.parts);
    int ok = !stopped(pic);
    for (int part = b.parts - 1; ok && part > 0; part--) {
        for (int i = box_begins(&b, part) - 1; i >= 0 && argb[i] == argb[i + 1]; i--) {
            const uint16_t right = b.again[i + 1] + (b.again[i + 1] != MAX_LENGTH);
            if (b.again[i] == right) break;
            b.again[i] = right;
        }
    }
    if (ok) {
        spread(pic, box_work, &b, b.parts);
        ok = !stopped(pic);
    }
    b.chain[0] = 0;
    for (int part = 1; ok && part < b.parts; part++) {
        for (int i = box_begins(&b, part); i < size; i++) {
            const uint32_t right = box_at(&b, i, b.chain[i - 1]);
            if (b.chain[i] == right) break;
            b.chain[i] = right;
        }
    }
    WebPSafeFree(b.again);
    return ok;
}

/* GetBackwardReferences for a quality under 25, at which it has no colour
 * cache and looks for nothing better afterwards. */
static int find_references(int width, int height, const uint32_t *const argb, int quality, int low_effort, int types, int cache_bits_max,
                           int do_no_cache, const VP8LHashChain *const chain, VP8LBackwardRefs *const refs, int *const cache_bits_best,
                           const WebPPicture *const pic, int percent_range, int *const percent) {
    forget_pieces(team(pic));
    /* (Blocks made here have no room for more.) */
    dfv_l_BackwardRefsClear(&refs[0]);
    dfv_l_BackwardRefsClear(&refs[1]);
    const int box = types == kLZ77Box;
    if (low_effort || quality >= 25 || do_no_cache || !(box || types == (kLZ77Standard | kLZ77RLE)) || width * height < WORTH) {
        return dfv_l_GetBackwardReferences(width, height, argb, quality, low_effort, types, cache_bits_max, do_no_cache, chain, refs,
                                           cache_bits_best, pic, percent_range, percent);
    }
    const int size = width * height, percent_start = *percent;
    Ways w = { .pic = pic, .width = width, .size = size, .argb = argb, .chain = chain };
    w.parts = GetMin(GetMax(team(pic)->threads, size >> 21), GetMin(PARTS, size / WORTH));
    /* (By the matches of the box there is one way.) */
    const int ways = box ? 1 : 2;
    VP8LHashChain around = { 0 };
    int ok = 1;
    if (box) {
        ok = dfv_l_HashChainInit(&around, size) && fill_box(pic, width, height, argb, chain, &around);
        w.chain = &around;
    }
    for (int i = 0; i < 2 * w.parts; i++) ok = (w.counts[i % 2][i / 2] = dfv_l_AllocateHistogram(0)) != NULL && ok;
    if (ok) {
        spread(pic, box ? count_matches_work : count_work, &w, ways * w.parts);
        ok = !stopped(pic) && so_far(pic, percent_start, percent_range, 1, 2, percent);
    }
    if (ok) {
        uint64_t costs[2] = { 0, WEBP_UINT64_MAX };
        for (int way = 0; way < ways; way++) {
            VP8LHistogram *const all = w.counts[way][0];
            for (int part = 1; part < w.parts; part++) {
                if (w.begins[way][part] != w.ends[way][part - 1]) count_part(&w, way, part, w.ends[way][part - 1]);
                HistogramAdd(w.counts[way][part], all, all);
            }
            costs[way] = dfv_l_HistogramEstimateBits(all);
        }
        w.best = costs[RUNS] < costs[MATCHES] ? RUNS : MATCHES;
    }
    for (int i = 0; i < 2 * w.parts; i++) dfv_l_FreeHistogram(w.counts[i % 2][i / 2]);
    for (int part = 0; ok && part < w.parts; part++) {
        w.blocks[part] = (PixOrCopyBlock *) WebPSafeMalloc(1, sizeof(PixOrCopyBlock) + w.n[w.best][part] * sizeof(PixOrCopy));
        ok = w.blocks[part] != NULL;
        if (ok) {
            /* (From here on they are the references', to be let go of with them.) */
            w.blocks[part]->next = NULL;
            w.blocks[part]->size = 0;
            *refs[0].tail = refs[0].last_block = w.blocks[part];
            refs[0].tail = &w.blocks[part]->next;
        }
    }
    if (ok) spread(pic, put_work, &w, w.parts);
    dfv_l_HashChainClear(&around);
    if (!ok) return pic->error_code == VP8_ENC_OK ? no_memory(pic) : 0;
    if (team(pic)->chain_once) dfv_l_HashChainClear((VP8LHashChain *) chain);
    *cache_bits_best = 0;
    return !stopped(pic) && WebPReportProgress(pic, percent_start + percent_range, percent);
}

/* ---- histograms ---- */

/* GetEntropyUnrefinedHelper and GetCombinedEntropyUnrefined_C (from libwebp),
 * which goes from each value that isn't the one before to the next: eight
 * values are looked at together, where most stay the same. */
static WEBP_INLINE void one_streak(uint32_t val, int i, uint32_t *const val_prev, int *const i_prev, VP8LBitEntropy *const bits,
                                   VP8LStreaks *const stats) {
    const int streak = i - *i_prev;
    if (*val_prev != 0) {
        bits->sum += *val_prev * streak;
        bits->nonzeros += streak;
        bits->nonzero_code = *i_prev;
        bits->entropy += VP8LFastSLog2(*val_prev) * streak;
        if (bits->max_val < *val_prev) bits->max_val = *val_prev;
    }
    stats->counts[*val_prev != 0] += streak > 3;
    stats->streaks[*val_prev != 0][streak > 3] += streak;
    *val_prev = val;
    *i_prev = i;
}

#if defined(__x86_64__)
#include <immintrin.h>

__attribute__((target("avx2"))) static void combined_entropy_avx2(const uint32_t X[], const uint32_t Y[], int length, VP8LBitEntropy *bits,
                                                                  VP8LStreaks *stats) {
    int i = 1, i_prev = 0;
    uint32_t prev = X[0] + Y[0];
    memset(stats, 0, sizeof(*stats));
    VP8LBitEntropyInit(bits);
    for (; i + 8 <= length; i += 8) {
        const __m256i now = _mm256_add_epi32(_mm256_loadu_si256((const __m256i *) (X + i)), _mm256_loadu_si256((const __m256i *) (Y + i)));
        const __m256i before = _mm256_add_epi32(_mm256_loadu_si256((const __m256i *) (X + i - 1)), _mm256_loadu_si256((const __m256i *) (Y + i - 1)));
        unsigned changed = ~_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(now, before))) & 0xff;
        for (; changed; changed &= changed - 1) {
            const int k = i + __builtin_ctz(changed);
            one_streak(X[k] + Y[k], k, &prev, &i_prev, bits, stats);
        }
    }
    for (; i < length; i++) {
        if (X[i] + Y[i] != prev) one_streak(X[i] + Y[i], i, &prev, &i_prev, bits, stats);
    }
    one_streak(0, i, &prev, &i_prev, bits, stats);
    bits->entropy = VP8LFastSLog2(bits->sum) - bits->entropy;
}
#endif

static void combined_entropy(const uint32_t X[], const uint32_t Y[], int length, VP8LBitEntropy *bits, VP8LStreaks *stats) {
#if defined(__x86_64__)
    if (atomic_load_explicit(&has_avx2, memory_order_relaxed)) {
        combined_entropy_avx2(X, Y, length, bits, stats);
        return;
    }
#endif
    VP8LGetCombinedEntropyUnrefined(X, Y, length, bits, stats);
}

typedef struct {
    const WebPPicture *pic;
    int width, height, bits, across;
    /* One histogram for every tile; and those that some share. */
    VP8LHistogramSet *raw, *joined;
    uint32_t *symbols;
} Tiles;

/* HistogramBuild and ComputeHistogramCost, a row of tiles. */
static void build_work(void *arg, int row) {
    const Tiles *const p = (const Tiles *) arg;
    if (cancelled(p->pic)) return;
    const Team *const t = team(p->pic);
    const int width = p->width, begin = (row << p->bits) * width, end = GetMin((row + 1) << p->bits, p->height) * width;
    const Piece *const pieces = t->pieces;
    int a = 0, b = t->n;
    while (b - a > 1) {
        const int middle = (a + b) / 2;
        *(pieces[middle].at <= begin ? &a : &b) = middle;
    }
    VP8LHistogram **const histos = p->raw->histograms + row * p->across;
    for (; a < t->n && pieces[a].at < end; a++) {
        int at = pieces[a].at, x = at % width;
        for (int k = 0; k < pieces[a].n && at < end; k++) {
            const PixOrCopy *const v = pieces[a].start + k;
            const int length = PixOrCopyLength(v);
            if (at >= begin) HistogramAddSinglePixOrCopy(histos[x >> p->bits], v, NULL, 0);
            at += length;
            for (x += length; x >= width; x -= width) {}
        }
    }
    for (int x = 0; x < p->across; x++) ComputeHistogramCost(histos[x]);
}

/* HistogramRemap's search, for one tile. */
static void remap_work(void *arg, int i) {
    const Tiles *const p = (const Tiles *) arg;
    const VP8LHistogram *const histo = p->raw->histograms[i];
    int64_t best = WEBP_INT64_MAX;
    p->symbols[i] = 0;
    if (histo == NULL || cancelled(p->pic)) return;
    for (int k = 0; k < p->joined->size; k++) {
        int64_t bits;
        if (HistogramAddThresh(p->joined->histograms[k], histo, best, &bits)) {
            best = bits;
            p->symbols[i] = k;
        }
    }
}

/* Of a turn of `join`: pairs drawn at random, of which each counts only if it
 * is better than all before it. */
typedef struct {
    int a, b;
    uint32_t seed;
    int better;
    uint64_t cost, costs[5];
} Pair;

/* Pairs a thread tries at a time; what one takes is a microsecond or less, so
 * that the threads don't sleep between lots. */
#define PAIRS 32

typedef struct {
    const WebPPicture *pic;
    VP8LHistogramSet *set;
    int fewest, *greedy, ok, stop;
    /* (For the bar.) */
    int percent_start, percent_range, *percent;
    Pair *pairs;
    int64_t threshold;
    int n, at_once;
    /* The lot, in 32 bits, how many shares it has, in 16, and how many of
     * them are taken, in 16: in one, so that nobody takes one of a lot that
     * is over. And how many are done. */
    uint32_t lots;
    _Atomic uint64_t lot;
    atomic_int done;
    /* How often the last share was long in coming. */
    uint32_t late;
} Join;

#define LOT(number, shares) ((uint64_t) (number) << 32 | (uint64_t) (shares) << 16)
#define SHARES(lot) ((int) ((lot) >> 16 & 0xffff))
#define TAKEN(lot) ((int) ((lot) & 0xffff))
#define NO_LOT LOT(UINT32_MAX, 0)

static void try_pairs(Join *const j, int share) {
    VP8LHistogram **const histograms = j->set->histograms;
    int64_t best = j->threshold;
    for (int i = share * PAIRS; i < GetMin((share + 1) * PAIRS, j->n); i++) {
        Pair *const p = j->pairs + i;
        const VP8LHistogram *const h1 = histograms[p->a], *const h2 = histograms[p->b];
        const int64_t sum = h1->bit_cost + h2->bit_cost;
        int64_t limit = best;
        SaturateAdd(sum, &limit);
        p->better = GetCombinedHistogramEntropy(h1, h2, limit, &p->cost, p->costs);
        if (p->better) best = (int64_t) p->cost - sum;
    }
}

#if defined(__x86_64__)
#define PAUSE() __builtin_ia32_pause()
#else
#define PAUSE() ((void) 0)
#endif
#if defined(_WIN32)
__declspec(dllimport) int __stdcall SwitchToThread(void);
#define GIVE_WAY() ((void) SwitchToThread())
#else
#include <sched.h>
#define GIVE_WAY() ((void) sched_yield())
#endif

#define PATIENCE 256

static void wait_a_little(int *const waited) {
    if (++*waited < PATIENCE) {
        PAUSE();
    } else {
        GIVE_WAY();
    }
}

static void join_help(Join *const j) {
    for (int waited = 0;;) {
        uint64_t lot = atomic_load_explicit(&j->lot, memory_order_acquire);
        if (lot == NO_LOT) return;
        if (TAKEN(lot) >= SHARES(lot) ||
            !atomic_compare_exchange_weak_explicit(&j->lot, &lot, lot + 1, memory_order_acq_rel, memory_order_relaxed)) {
            wait_a_little(&waited);
            continue;
        }
        waited = 0;
        try_pairs(j, TAKEN(lot));
        atomic_fetch_add_explicit(&j->done, 1, memory_order_release);
    }
}

/* All pairs that are drawn, with those that help. */
static void try_lot(Join *const j) {
    const int shares = (j->n + PAIRS - 1) / PAIRS;
    if (shares < 3) {
        for (int i = 0; i < shares; i++) try_pairs(j, i);
        return;
    }
    atomic_store_explicit(&j->done, 0, memory_order_relaxed);
    atomic_store_explicit(&j->lot, LOT(++j->lots, shares), memory_order_release);
    for (;;) {
        const int share = TAKEN(atomic_fetch_add_explicit(&j->lot, 1, memory_order_acq_rel));
        if (share >= shares) break;
        try_pairs(j, share);
        atomic_fetch_add_explicit(&j->done, 1, memory_order_relaxed);
    }
    int waited = 0;
    while (atomic_load_explicit(&j->done, memory_order_acquire) < shares) wait_a_little(&waited);
    if (waited < PATIENCE) return;
    if (++j->late > 16 && j->late * 8 > j->lots) {
        /* Others have the CPUs: whoever helps is stopped halfway time and
         * again. It is quicker alone. */
        j->at_once = 1;
        atomic_store_explicit(&j->lot, NO_LOT, memory_order_release);
    }
}

/* HistogramCombineStochastic (from libwebp). */
static void join_work(void *arg, int i) {
    Join *const j = (Join *) arg;
    if (i > 0) {
        join_help(j);
        return;
    }
    VP8LHistogramSet *const set = j->set;
    VP8LHistogram **const histograms = set->histograms;
    const int turns = set->size, patience = turns / 2;
    uint32_t seed = 1;
    HistoQueue queue;
    j->ok = HistoQueueInit(&queue, 9);
    for (int turn = 0, failed = 0; j->ok && turn < turns && set->size >= j->fewest && ++failed < patience; turn++) {
        /* (Each turn has fewer pairs to try than the one before.) */
        if (stopped(j->pic) || !so_far(j->pic, j->percent_start, j->percent_range, turn * (2 * (int64_t) turns - turn), (int64_t) turns * turns, j->percent)) {
            j->stop = 1;
            break;
        }
        const uint32_t others = set->size - 1, range = others * set->size;
        j->threshold = queue.size == 0 ? 0 : queue.queue[0].cost_diff;
        for (int left = set->size / 2; left > 0; left -= j->n) {
            j->n = GetMin(left, j->at_once);
            for (int k = 0; k < j->n; k++) {
                const uint32_t drawn = MyRand(&seed) % range;
                const int a = drawn / others, b = drawn % others + (drawn % others >= (uint32_t) a);
                j->pairs[k] = (Pair) { .a = GetMin(a, b), .b = GetMax(a, b), .seed = seed };
            }
            try_lot(j);
            for (int k = 0; k < j->n; k++) {
                const Pair *const p = j->pairs + k;
                if (!p->better) continue;
                const int64_t change = (int64_t) (p->cost - (histograms[p->a]->bit_cost + histograms[p->b]->bit_cost));
                if (change >= j->threshold) continue;
                HistogramPair *const last = queue.queue + queue.size++;
                last->idx1 = p->a;
                last->idx2 = p->b;
                last->cost_diff = j->threshold = change;
                last->cost_combo = p->cost;
                memcpy(last->costs, p->costs, sizeof(last->costs));
                HistoQueueUpdateHead(&queue, last);
                if (queue.size == queue.max_size) {
                    /* (libwebp draws no more.) */
                    seed = p->seed;
                    left = 0;
                    break;
                }
            }
        }
        if (queue.size == 0) continue;

        const int one = queue.queue[0].idx1, two = queue.queue[0].idx2;
        HistogramAdd(histograms[two], histograms[one], histograms[one]);
        UpdateHistogramCost(queue.queue[0].cost_combo, queue.queue[0].costs, histograms[one]);
        HistogramSetRemoveHistogram(set, two);
        for (int k = 0; k < queue.size;) {
            HistogramPair *const p = queue.queue + k;
            const int first = p->idx1 == one || p->idx1 == two, second = p->idx2 == one || p->idx2 == two;
            if (first && second) {
                HistoQueuePopPair(&queue, p);
                continue;
            }
            if (first || second) {
                HistoQueueFixPair(two, one, p);
                if (!HistoQueueUpdatePair(histograms[p->idx1], histograms[p->idx2], 0, p)) {
                    HistoQueuePopPair(&queue, p);
                    continue;
                }
            }
            HistoQueueFixPair(set->size, two, p);
            HistoQueueUpdateHead(&queue, p);
            k++;
        }
        failed = 0;
    }
    HistoQueueClear(&queue);
    *j->greedy = set->size <= j->fewest;
    atomic_store_explicit(&j->lot, NO_LOT, memory_order_release);
}

/* 0 when there is no memory for it, or when it is to stop. */
static int join(const WebPPicture *const pic, VP8LHistogramSet *const set, int fewest, int *const greedy, int percent_range, int *const percent) {
    *greedy = 1;
    if (set->size < fewest) return 1;
    const int helpers = set->size / 2 / PAIRS < 3 ? 1 : GetMin(8, team(pic)->threads);
    /* (A lot may be over early: alone none is tried for nothing.) */
    Join j = { .pic = pic, .set = set, .fewest = fewest, .greedy = greedy, .at_once = helpers == 1 ? 1 : 2 * helpers * PAIRS,
               .percent_start = *percent, .percent_range = percent_range, .percent = percent };
    j.pairs = (Pair *) WebPSafeMalloc(j.at_once, sizeof(*j.pairs));
    if (j.pairs == NULL) return no_memory(pic);
    atomic_store(&j.lot, 0);
    spread(pic, join_work, &j, helpers);
    WebPSafeFree(j.pairs);
    return j.stop ? 0 : j.ok ? 1 : no_memory(pic);
}

/* VP8LGetHistoImageSymbols. */
static int share_histograms(int width, int height, const VP8LBackwardRefs *const refs, int quality, int low_effort, int bits, int cache_bits,
                             VP8LHistogramSet *const joined, VP8LHistogram *const tmp, uint32_t *const symbols,
                             const WebPPicture *const pic, int percent_range, int *const percent) {
    if (low_effort || bits == 0 || width * height < WORTH) {
        return dfv_l_GetHistoImageSymbols(width, height, refs, quality, low_effort, bits, cache_bits, joined, tmp, symbols, pic, percent_range,
                                          percent);
    }
    if (!cut_up(pic, refs)) return 0;
    const int across = VP8LSubSampleSize(width, bits), down = VP8LSubSampleSize(height, bits), size = across * down;
    VP8LHistogramSet *const raw = dfv_l_AllocateHistogramSet(size, cache_bits);
    if (raw == NULL) return no_memory(pic);
    dfv_l_HistogramSetClear(raw);
    Tiles p = { .pic = pic, .width = width, .height = height, .bits = bits, .across = across, .raw = raw, .joined = joined, .symbols = symbols };
    spread(pic, build_work, &p, down);

    /* (HistogramCopyAndAnalyze's other half.) */
    joined->size = 0;
    for (int i = 0; i < size; i++) {
        const VP8LHistogram *const histo = raw->histograms[i];
        if (histo->is_used[LITERAL] || histo->is_used[RED] || histo->is_used[BLUE] || histo->is_used[ALPHA] || histo->is_used[DISTANCE]) {
            HistogramCopy(histo, joined->histograms[joined->size++]);
        } else {
            raw->histograms[i] = NULL;
        }
    }
    if (joined->size > BIN_SIZE * 2 && quality < 100) {
        HistogramAnalyzeEntropyBin(joined, 0);
        HistogramCombineEntropyBin(joined, tmp, BIN_SIZE, GetCombineCostFactor(size, quality), 0);
    }
    const int fewest = (int) (1 + DivRound(quality * quality * quality * (MAX_HISTO_GREEDY - 1), 100 * 100 * 100));
    int greedy, ok = !stopped(pic);
    const int percent_start = *percent;
    ok = ok && join(pic, joined, fewest, &greedy, percent_range, percent);
    if (ok && greedy && !HistogramCombineGreedy(joined)) ok = no_memory(pic);
    if (ok && !stopped(pic)) {
        if (joined->size > 1) {
            spread(pic, remap_work, &p, size);
        } else {
            memset(symbols, 0, size * sizeof(*symbols));
        }
        const int n = joined->size;
        dfv_l_HistogramSetClear(joined);
        joined->size = n;
        for (int i = 0; i < size; i++) {
            VP8LHistogram *const histo = raw->histograms[i];
            if (histo != NULL) {
                HistogramAdd(histo, joined->histograms[symbols[i]], joined->histograms[symbols[i]]);
            } else if (n > 1) {
                symbols[i] = symbols[i - 1];
            }
        }
        ok = !stopped(pic) && WebPReportProgress(pic, percent_start + percent_range, percent);
    }
    dfv_l_FreeHistogramSet(raw);
    return ok && pic->error_code == VP8_ENC_OK;
}

/* ---- libwebp's encoder, with these in it ---- */

static int count_colours(const WebPPicture *pic, const uint32_t *argb, int width, int height, uint32_t (*histo)[256]);
static int take_over(VP8LEncoder *enc);
static int make_indexes_room(VP8LEncoder *enc, int width, int height);
static int find_palette(const WebPPicture *pic, uint32_t *palette);
static int apply_palette(const uint32_t *src, uint32_t src_stride, uint32_t *dst, uint32_t dst_stride, const uint32_t *palette, int palette_size,
                         int width, int height, int xbits, const WebPPicture *pic);
static int store_image(VP8LBitWriter *bw, int width, int bits, const VP8LBackwardRefs *refs, const uint32_t *symbols,
                       const HuffmanTreeCode *codes, const WebPPicture *pic);
static void subtract_green(const WebPPicture *pic, uint32_t *argb, int n);

#undef VP8LResidualImage
#undef VP8LColorSpaceTransform
#undef VP8LHashChainFill
#undef VP8LGetBackwardReferences
#undef VP8LGetHistoImageSymbols
#define VP8LResidualImage make_residuals
#define VP8LColorSpaceTransform transform_colours
#define VP8LHashChainFill fill_hash_chain
#define VP8LGetBackwardReferences find_references
#define VP8LGetHistoImageSymbols share_histograms
#define VP8LSubtractGreenFromBlueAndRed(argb, n) subtract_green(enc->pic, argb, n)
/* (Known, and what is written of it says it in either case.) */
#define WebPPictureHasTransparency(pic) (team(pic)->cover)
#define GetColorPalette find_palette
#define DFV_PALETTE apply_palette
#define DFV_PALETTE_ROOM make_indexes_room
#define DFV_COUNT count_colours
#define DFV_COPY take_over
#define DFV_STORE store_image
/* (store_image makes the room it needs.) */
#define DFV_ROOM(size) (1 << 16)

#include "src/enc/vp8l_enc.c"

/* GetColorPalette, in bands of rows: the colours of each, and those of them
 * all, are the pixels of small pictures. (They come sorted.) */
#undef GetColorPalette

typedef struct {
    const WebPPicture *pic;
    int bands;
    int *n;
    uint32_t *colours;
} Palettes;

static void palette_work(void *arg, int band) {
    const Palettes *const p = (const Palettes *) arg;
    WebPPicture rows = *p->pic;
    if (cancelled(p->pic)) return;
    const int y = (int) ((int64_t) p->pic->height * band / p->bands);
    rows.argb += (size_t) y * rows.argb_stride;
    rows.height = (int) ((int64_t) p->pic->height * (band + 1) / p->bands) - y;
    p->n[band] = GetColorPalette(&rows, p->colours + (size_t) band * MAX_PALETTE_SIZE);
}

static int find_palette(const WebPPicture *pic, uint32_t *palette) {
    const int size = pic->width * pic->height, bands = GetMin(GetMax(team(pic)->threads, size >> 22), GetMin(pic->height, size / WORTH));
    if (bands < 2) return GetColorPalette(pic, palette);
    Palettes p = { .pic = pic, .bands = bands };
    p.colours = (uint32_t *) WebPSafeMalloc(bands, MAX_PALETTE_SIZE * sizeof(*p.colours) + sizeof(*p.n));
    if (p.colours == NULL) return GetColorPalette(pic, palette);
    p.n = (int *) (p.colours + (size_t) bands * MAX_PALETTE_SIZE);
    /* (A band that is left out has too many, and the save is over.) */
    for (int band = 0; band < bands; band++) p.n[band] = MAX_PALETTE_SIZE + 1;
    spread(pic, palette_work, &p, bands);
    int all = 0;
    for (int band = 0; band < bands && all <= MAX_PALETTE_SIZE; band++) {
        if (p.n[band] > MAX_PALETTE_SIZE) {
            all = MAX_PALETTE_SIZE + 1;
        } else {
            memmove(p.colours + all, p.colours + (size_t) band * MAX_PALETTE_SIZE, p.n[band] * sizeof(*p.colours));
            WebPPicture colours = *pic;
            colours.argb = p.colours;
            colours.argb_stride = colours.width = all + p.n[band];
            colours.height = 1;
            uint32_t merged[MAX_PALETTE_SIZE];
            all = GetColorPalette(&colours, merged);
            if (all <= MAX_PALETTE_SIZE) memcpy(p.colours, merged, all * sizeof(*merged));
        }
    }
    if (all <= MAX_PALETTE_SIZE && palette != NULL) memcpy(palette, p.colours, all * sizeof(*palette));
    WebPSafeFree(p.colours);
    return all;
}

/* ApplyPalette, in bands of rows. */
typedef struct {
    const uint32_t *src, *palette;
    uint32_t *dst;
    uint32_t src_stride, dst_stride;
    int palette_size, width, height, xbits, bands;
    const WebPPicture *pic;
} Indexes;

static void indexes_work(void *arg, int band) {
    const Indexes *const p = (const Indexes *) arg;
    if (cancelled(p->pic)) return;
    const int y = (int) ((int64_t) p->height * band / p->bands), end = (int) ((int64_t) p->height * (band + 1) / p->bands);
    ApplyPalette(p->src + (size_t) y * p->src_stride, p->src_stride, p->dst + (size_t) y * p->dst_stride, p->dst_stride, p->palette, p->palette_size,
                 p->width, end - y, p->xbits, p->pic);
}

static int apply_palette(const uint32_t *src, uint32_t src_stride, uint32_t *dst, uint32_t dst_stride, const uint32_t *palette, int palette_size,
                         int width, int height, int xbits, const WebPPicture *pic) {
    Indexes p = { src, palette, dst, src_stride, dst_stride, palette_size, width, height, xbits, 1, pic };
    p.bands = GetMax(1, GetMin(GetMax(team(pic)->threads, width * height >> 22), GetMin(height, width * height / WORTH)));
    spread(pic, indexes_work, &p, p.bands);
    return !stopped(pic) && pic->error_code == VP8_ENC_OK;
}

/* AnalyzeEntropy's histograms, in bands of rows. */
typedef struct {
    const WebPPicture *pic;
    const uint32_t *argb;
    int width, height, bands;
    Histograms *histos;
} Colours;

static void colours_work(void *arg, int band) {
    const Colours *const c = (const Colours *) arg;
    if (cancelled(c->pic)) return;
    HistogramBuckets *const histo = c->histos[band].category;
    const int width = c->width, end = (int) ((int64_t) c->height * (band + 1) / c->bands);
    int y = (int) ((int64_t) c->height * band / c->bands);
    const uint32_t *row = c->argb + (size_t) y * width;
    uint32_t before = y ? row[-1] : row[0];
    for (; y < end; y++, row += width) {
        const uint32_t *const above = y ? row - width : NULL;
        for (int x = 0; x < width; x++) {
            const uint32_t pix = row[x], difference = VP8LSubPixels(pix, before);
            before = pix;
            if (difference == 0 || (above != NULL && pix == above[x])) continue;
            AddSingle(pix, histo[kHistoAlpha], histo[kHistoRed], histo[kHistoGreen], histo[kHistoBlue]);
            AddSingle(difference, histo[kHistoAlphaPred], histo[kHistoRedPred], histo[kHistoGreenPred], histo[kHistoBluePred]);
            AddSingleSubGreen(pix, histo[kHistoRedSubGreen], histo[kHistoBlueSubGreen]);
            AddSingleSubGreen(difference, histo[kHistoRedPredSubGreen], histo[kHistoBluePredSubGreen]);
            ++histo[kHistoPalette][HashPix(pix)];
        }
    }
}

/* Returns the rows that are counted: all, or none for libwebp to do. */
static int count_colours(const WebPPicture *pic, const uint32_t *argb, int width, int height, uint32_t (*histo)[256]) {
    const int size = width * height, bands = GetMin(GetMax(team(pic)->threads, size >> 21), GetMin(height, size / WORTH));
    if (bands < 2) return 0;
    Colours c = { .pic = pic, .argb = argb, .width = width, .height = height, .bands = bands };
    c.histos = (Histograms *) WebPSafeCalloc(bands, sizeof(*c.histos));
    if (c.histos == NULL) return 0;
    spread(pic, colours_work, &c, bands);
    for (int band = 0; band < bands; band++) VP8LAddVectorEq(c.histos[band].category[0], histo[0], kHistoTotal * NUM_BUCKETS);
    WebPSafeFree(c.histos);
    return height;
}

typedef struct {
    uint32_t *argb;
    int n;
} Greens;

static void green_work(void *arg, int i) {
    const Greens *const g = (const Greens *) arg;
    (VP8LSubtractGreenFromBlueAndRed)(g->argb + (size_t) i * WORTH, GetMin(WORTH, g->n - i * WORTH));
}

static void subtract_green(const WebPPicture *pic, uint32_t *argb, int n) {
    Greens g = { argb, n };
    spread(pic, green_work, &g, (n + WORTH - 1) / WORTH);
}

/* MakeInputImageCopy without the copy: there is one way to encode a picture
 * here, so that nobody asks for it as it was. */
static int take_over(VP8LEncoder *const enc) {
    const int width = enc->pic->width, height = enc->pic->height;
    const int bits = GetMin(enc->predictor_transform_bits, enc->cross_color_transform_bits);
    /* (As AllocateTransformBuffer has it; the rows are libwebp's own
     * VP8LResidualImage's.) */
    const uint64_t rows = 2 * (width + 1) + (2 * width + 3) / 4;
    ClearTransformBuffer(enc);
    enc->transform_mem = (uint32_t *) WebPSafeMalloc(rows + (uint64_t) VP8LSubSampleSize(width, bits) * VP8LSubSampleSize(height, bits),
                                                     sizeof(*enc->transform_mem));
    if (enc->transform_mem == NULL) return no_memory(enc->pic);
    /* (Up to 16 colours libwebp tries fill_box's way too.) */
    team(enc->pic)->chain_once = enc->palette_size == 0 || enc->palette_size > 16;
    enc->argb = enc->pic->argb;
    enc->argb_scratch = enc->transform_mem;
    enc->transform_data = enc->transform_mem + rows;
    enc->argb_content = kEncoderNone;
    enc->current_width = width;
    return 1;
}

/* From 17 colours on an index takes a pixel's place. */
static int make_indexes_room(VP8LEncoder *enc, int width, int height) {
    return width == enc->pic->width ? take_over(enc) : AllocateTransformBuffer(enc, width, height);
}

/* ---- the bits ---- */

/* As many pieces as a thread writes at a time. */
#define TOGETHER 16

/* libwebp's writer hands on 32 bits at a time on x86-64, and 16 on everything
 * else. Threads meet at such words: one that began in the middle of a larger
 * one would first write zeros over the end of the one before it. */
#define OUT_BITS VP8L_WRITER_BITS
#define OUT_BYTES(at) ((at) / OUT_BITS * VP8L_WRITER_BYTES)

typedef struct {
    /* The bits it takes; then where it begins, from `to` on. */
    uint64_t at;
    /* What doesn't fill a word at its end, and where that word is: others have
     * their bits in it too. */
    uint32_t left;
    uint8_t *last;
} Run;

typedef struct {
    const WebPPicture *pic;
    int width, bits, across;
    const uint32_t *symbols;
    const HuffmanTreeCode *codes;
    Run *runs;
    /* NULL while the bits are counted. */
    uint8_t *to, *end;
} Bits;

/* StoreImageToBitMask, of one piece (from libwebp); or without `bw` only how
 * many bits that is. */
static WEBP_INLINE uint64_t store_piece(const Bits *const p, const Piece *const piece, VP8LBitWriter *const bw) {
    int y = piece->at / p->width, x = piece->at - y * p->width, tile = -1;
    const HuffmanTreeCode *codes = NULL;
    uint64_t count = 0;
    for (int k = 0; k < piece->n; k++) {
        const PixOrCopy *const v = piece->start + k;
        const int ix = (y >> p->bits) * p->across + (x >> p->bits);
        if (ix != tile) {
            tile = ix;
            codes = p->codes + 5 * (p->symbols[ix] >> 8 & 0xffff);
        }
        if (PixOrCopyIsLiteral(v)) {
            const int alpha = PixOrCopyLiteral(v, 3), red = PixOrCopyLiteral(v, 2), green = PixOrCopyLiteral(v, 1), blue = PixOrCopyLiteral(v, 0);
            if (bw == NULL) {
                count += codes[0].code_lengths[green] + codes[1].code_lengths[red] + codes[2].code_lengths[blue] + codes[3].code_lengths[alpha];
            } else {
                WriteHuffmanCode(bw, codes, green);
                WriteHuffmanCode(bw, codes + 1, red);
                WriteHuffmanCode(bw, codes + 2, blue);
                WriteHuffmanCode(bw, codes + 3, alpha);
            }
        } else if (PixOrCopyIsCacheIdx(v)) {
            const int code = 256 + NUM_LENGTH_CODES + PixOrCopyCacheIdx(v);
            if (bw == NULL) {
                count += codes->code_lengths[code];
            } else {
                WriteHuffmanCode(bw, codes, code);
            }
        } else {
            int length, distance, more_length, more_distance, n_length, n_distance;
            VP8LPrefixEncode(v->len, &length, &n_length, &more_length);
            VP8LPrefixEncode(PixOrCopyDistance(v), &distance, &n_distance, &more_distance);
            if (bw == NULL) {
                count += codes->code_lengths[256 + length] + n_length + codes[4].code_lengths[distance] + n_distance;
            } else {
                WriteHuffmanCodeWithExtraBits(bw, codes, 256 + length, more_length, n_length);
                WriteHuffmanCode(bw, codes + 4, distance);
                VP8LPutBits(bw, more_distance, n_distance);
            }
        }
        for (x += PixOrCopyLength(v); x >= p->width; x -= p->width) y++;
    }
    return count;
}

static void store_work(void *arg, int i) {
    const Bits *const p = (const Bits *) arg;
    const Team *const t = team(p->pic);
    const Piece *piece = t->pieces + i * TOGETHER, *const end = t->pieces + GetMin((i + 1) * TOGETHER, t->n);
    Run *const run = p->runs + i;
    if (cancelled(p->pic)) {
        run->at = 0;
    } else if (p->to == NULL) {
        uint64_t count = 0;
        for (; piece < end; piece++) count += store_piece(p, piece, NULL);
        run->at = count;
    } else {
        /* (Its first word is another's too, whose bits come into it later; and
         * no writer here is ever short of room.) */
        uint8_t *const to = p->to + OUT_BYTES(run->at);
        VP8LBitWriter bw = { .buf = to, .cur = to, .end = p->end, .used = (int) (run->at % OUT_BITS) };
        for (; piece < end; piece++) store_piece(p, piece, &bw);
        if (bw.used >= OUT_BITS) VP8LPutBitsFlushBits(&bw);
        run->left = (uint32_t) bw.bits;
        run->last = bw.cur;
    }
}

/* `bits` more in a word (and none in the next, where that is one of 16). */
static void add_bits(uint8_t *const word, uint32_t bits) {
    uint32_t v;
    memcpy(&v, word, 4);
    v |= bits;
    memcpy(word, &v, 4);
}

/* The bits are counted, so that everybody knows where to write, and the
 * buffer is as large as it must be. */
static int store_image(VP8LBitWriter *bw, int width, int bits, const VP8LBackwardRefs *refs, const uint32_t *symbols,
                       const HuffmanTreeCode *codes, const WebPPicture *pic) {
    if (bits == 0) return StoreImageToBitMask(bw, width, bits, refs, symbols, codes, pic);
    if (!cut_up(pic, refs)) return 0;
    const int n = (team(pic)->n + TOGETHER - 1) / TOGETHER;
    Bits p = { .pic = pic, .width = width, .bits = bits, .across = VP8LSubSampleSize(width, bits), .symbols = symbols, .codes = codes };
    p.runs = (Run *) WebPSafeMalloc(n, sizeof(*p.runs));
    if (p.runs == NULL) return no_memory(pic);
    spread(pic, store_work, &p, n);
    if (bw->used >= OUT_BITS) VP8LPutBitsFlushBits(bw);
    uint64_t at = bw->used;
    for (int i = 0; i < n; i++) {
        const uint64_t begins = at;
        at += p.runs[i].at;
        p.runs[i].at = begins;
    }
    /* (And some for the end of the file.) */
    const size_t so_far = bw->cur - bw->buf, size = so_far + OUT_BYTES(at) + 64;
    int ok = !bw->error && !stopped(pic);
    if (ok && size > (size_t) (bw->end - bw->buf)) {
        uint8_t *const larger = (uint8_t *) WebPSafeMalloc(1, size);
        ok = larger != NULL;
        if (ok) {
            memcpy(larger, bw->buf, so_far);
            WebPSafeFree(bw->buf);
            bw->buf = larger;
            bw->cur = larger + so_far;
            bw->end = larger + size;
        }
    }
    if (ok) {
        p.to = bw->cur;
        p.end = bw->end;
        spread(pic, store_work, &p, n);
        ok = !stopped(pic);
    }
    if (ok) {
        /* (Every other word was filled by somebody.) */
        uint32_t last = 0;
        bw->cur = p.to + OUT_BYTES(at);
        memcpy(bw->cur, &last, 4);
        add_bits(p.to, (uint32_t) bw->bits);
        for (int i = 0; i < n; i++) add_bits(p.runs[i].last, p.runs[i].left);
        memcpy(&last, bw->cur, 4);
        bw->bits = last;
        bw->used = (int) (at % OUT_BITS);
    }
    WebPSafeFree(p.runs);
    return ok || (pic->error_code == VP8_ENC_OK && no_memory(pic));
}

/* ---- one picture ---- */

typedef void (*Spread)(int threads, Work work, void *arg, int n);

/* `exact`: transparent pixels keep their colours. (And nobody looks for them
 * at every step.) 0 or libwebp's error. */
static int set_up(WebPConfig *const config, WebPPicture *const p, Team *const t, uint32_t *argb, int w, int h, float quality, int method,
                  WebPProgressHook progress, void *user) {
    if (!WebPConfigInit(config) || !WebPPictureInit(p)) return VP8_ENC_ERROR_INVALID_CONFIGURATION;
    config->lossless = 1;
    config->quality = quality;
    config->method = method;
    config->pass = 1;
    config->exact = 1;
    if (!WebPValidateConfig(config) || method > 4) return VP8_ENC_ERROR_INVALID_CONFIGURATION;
    atomic_store_explicit(&has_avx2, VP8GetCPUInfo != NULL && VP8GetCPUInfo(kAVX2), memory_order_relaxed);
    p->use_argb = 1;
    p->width = w;
    p->height = h;
    p->argb = argb;
    p->argb_stride = w;
    p->custom_ptr = user;
    p->user_data = t;
    p->progress_hook = progress;
    return VP8_ENC_OK;
}

/* A whole WebP file without extra chunks. `argb`, `w` pixels a row, is used up;
 * `cover`: with its opacity.
 * `write` gets the file from its first byte on, `progress` is asked whether to
 * go on, on any thread, and both find `user` by dfv_webp_user. Returns
 * libwebp's error code. */
int dfv_webp_lossless(uint32_t *argb, int w, int h, int cover, float quality, int method, WebPWriterFunction write, WebPProgressHook progress, void *user,
                      Spread spread, int threads) {
    WebPConfig config;
    WebPPicture p;
    Team t = { .spread = spread, .threads = threads, .cover = cover };
    const int error = set_up(&config, &p, &t, argb, w, h, quality, method, progress, user);
    if (error != VP8_ENC_OK) return error;
    p.writer = write;
    const int ok = dfv_l_EncodeImage(&config, &p);
    forget_pieces(&t);
    if (ok) return VP8_ENC_OK;
    return p.error_code != VP8_ENC_OK ? p.error_code : VP8_ENC_ERROR_BAD_WRITE;
}

/* The opacity of a picture with loss, itself without: what of an ALPH chunk
 * comes after its first byte, as EncodeAlphaInternal (alpha_enc.c) makes it;
 * `*out` is for dfv_webp_free. `a`, `w` x `h`, is left as it was filtered:
 * `*filter` says how. `argb` is room for as many pixels. */
int dfv_webp_alpha(uint8_t *a, uint32_t *argb, int w, int h, int method, WebPProgressHook progress, void *user, Spread spread, int threads,
                   int *filter, uint8_t **out, size_t *size) {
    const size_t n = (size_t) w * h;
    uint8_t seen[256] = {0};
    int levels = 0;
    for (size_t i = 0; i < n; i++) seen[a[i]] = 1;
    for (int i = 0; i < 256; i++) levels += seen[i];
    /* (As GetFilterMap; which, of more than 192, tries it without one too.) */
    *filter = levels <= 16 ? WEBP_FILTER_NONE : WebPEstimateBestFilter(a, w, h, w);
    if (*filter != WEBP_FILTER_NONE) {
        uint8_t *const filtered = (uint8_t *) malloc(n);
        if (filtered == NULL) return VP8_ENC_ERROR_OUT_OF_MEMORY;
        VP8FiltersInit();
        WebPFilters[*filter](a, w, h, w, filtered);
        memcpy(a, filtered, n);
        free(filtered);
    }
    for (size_t i = 0; i < n; i++) argb[i] = (uint32_t) a[i] << 8;
    WebPConfig config;
    WebPPicture p;
    Team t = { .spread = spread, .threads = threads };
    int error = set_up(&config, &p, &t, argb, w, h, 8.f * method, method, progress, user);
    if (error != VP8_ENC_OK) return error;
    VP8LBitWriter bw;
    if (!VP8LBitWriterInit(&bw, 1 << 16)) return VP8_ENC_ERROR_OUT_OF_MEMORY;
    const int ok = dfv_l_EncodeStream(&config, &p, &bw);
    forget_pieces(&t);
    *out = VP8LBitWriterFinish(&bw);
    *size = VP8LBitWriterNumBytes(&bw);
    if (ok && !bw.error) return VP8_ENC_OK;
    VP8LBitWriterWipeOut(&bw);
    *out = NULL;
    return p.error_code != VP8_ENC_OK ? p.error_code : VP8_ENC_ERROR_BITSTREAM_OUT_OF_MEMORY;
}

void *dfv_webp_user(const WebPPicture *p) { return p->custom_ptr; }
