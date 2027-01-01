/* libwebp's lossy encoder in pieces that several threads can take at once
 * (dfv_engine/src/export/webp.rs, PHASE5_DESIGN 5.1).
 *
 * libwebp encodes on one thread, and at Python's settings (method 2) it works
 * out every macroblock twice, once to count its symbols and once to write
 * them. Here its own functions do that work once, in an order that threads
 * can share:
 *
 *   dfv_webp_yuv      RGB or RGBA to YUV, any rows
 *   dfv_webp_analyse  a row of macroblocks, any row; then dfv_webp_segments
 *   dfv_webp_choose   the modes and levels; a row stays two macroblocks
 *                     behind the row above, whose pixels it predicts from
 *   dfv_webp_count    the symbols of a row, any row that is chosen like the
 *                     one above it; then dfv_webp_tally row after row, then
 *                     dfv_webp_settle
 *   dfv_webp_code     the arithmetic coder, any rows (see `Bits`)
 *
 * and dfv_webp_head gives the part of the frame before the symbols. The file
 * is libwebp's, byte for byte (tests/export_webp.rs holds it against
 * WebPEncode). Nothing here waits, makes a thread or takes a lock.
 *
 * What libwebp keeps `static` is had by including its files; their outer
 * names are renamed so that they don't meet the library's own. */
#include "mem.h"

#include "src/dec/common_dec.h"
#include "src/dsp/dsp.h"
#include "src/dsp/yuv.h"
#include "src/enc/cost_enc.h"
#include "src/enc/vp8i_enc.h"
#include "src/utils/bit_writer_utils.h"
#include "src/utils/endian_inl_utils.h"
#include "src/utils/utils.h"
#include "src/webp/encode.h"

/* ---- the arithmetic coder ------------------------------------------------
 *
 * libwebp's VP8BitWriter (src/utils/bit_writer_utils.c) comes down to one
 * long number: a symbol that is 1 adds a share of the range to it, and each
 * step doubles both until the range is above 127 again. So the number can be
 * worked out in parts and added up, each part at the bit where the doublings
 * before it end. A part needs to know only the range it starts with, and a
 * coder soon forgets which that was: one that starts with any range some
 * hundred symbols earlier arrives with the right one (which is checked:
 * a part says with which range it ended). */
typedef struct {
    uint64_t low;    /* the end of the number, not in `buf` yet: 8 + n bits */
    uint32_t range;  /* 128 to 255: libwebp's `range` + 1 */
    int n;
    uint64_t doubled;
    uint8_t *buf;
    size_t pos, size;
    int failed;      /* no memory: what comes is thrown away */
} Bits;

static int bits_room(Bits *const b) {
    if (b->size - b->pos >= 8) return 1;
    const size_t size = b->size + b->size / 2 + (1 << 16);
    uint8_t *const buf = b->failed ? NULL : (uint8_t *) realloc(b->buf, size);
    if (!buf) {
        b->failed = 1;
        return 0;
    }
    b->buf = buf;
    b->size = size;
    return 1;
}

/* Four bytes from the number's end into `buf`. */
static void bits_flush(Bits *const b) {
    const int rest = b->n - 24;
    const uint64_t top = b->low >> rest;
    b->low &= ((uint64_t) 1 << rest) - 1;
    b->n -= 32;
    if (!bits_room(b)) return;
    if (top >> 32) {
        size_t p = b->pos;
        while (p > 0 && ++b->buf[--p] == 0) {}
    }
    for (int i = 0; i < 4; i++) b->buf[b->pos++] = (uint8_t) (top >> (24 - 8 * i));
}

static WEBP_INLINE int bits_put(Bits *const b, int bit, int prob) {
    const uint32_t split = 1 + (((b->range - 1) * prob) >> 8);
    uint32_t range = split;
    if (bit) {
        b->low += split;
        range = b->range - split;
    }
    const int shift = 7 ^ BitsLog2Floor(range);
    b->range = range << shift;
    b->low <<= shift;
    b->n += shift;
    b->doubled += shift;
    if (b->n >= 48) bits_flush(b);
    return bit;
}

/* ---- libwebp's own ------------------------------------------------------- */

#define VP8PutBit(bw, bit, prob) bits_put((Bits *) (bw), (bit), (prob))
#define VP8PutBitUniform(bw, bit) bits_put((Bits *) (bw), (bit), 128)
#define VP8BitWriterPos(bw) ((uint64_t) 0)
#define VP8Cat3 dfv_VP8Cat3
#define VP8Cat4 dfv_VP8Cat4
#define VP8Cat5 dfv_VP8Cat5
#define VP8Cat6 dfv_VP8Cat6
#define VP8EncLoop dfv_VP8EncLoop
#define VP8EncTokenLoop dfv_VP8EncTokenLoop
#define VP8RecordCoeffs(ctx, res) count_block(it, (ctx), (res))
#define GetPSNR frame_GetPSNR
static int count_block(VP8EncIterator *it, int ctx, const VP8Residual *res);
#include "src/enc/frame_enc.c"
#undef VP8PutBit
#undef VP8PutBitUniform
#undef VP8BitWriterPos
#undef VP8EncLoop
#undef VP8EncTokenLoop
#undef VP8RecordCoeffs
#undef GetPSNR

#define VP8EncAnalyze dfv_VP8EncAnalyze
#include "src/enc/analysis_enc.c"
#undef VP8EncAnalyze

#define WebPGetEncoderVersion dfv_WebPGetEncoderVersion
#define WebPEncodingSetError dfv_WebPEncodingSetError
#define WebPReportProgress dfv_WebPReportProgress
#define WebPEncode dfv_WebPEncode
int WebPEncodingSetError(const WebPPicture *pic, WebPEncodingError error);
int WebPReportProgress(const WebPPicture *pic, int percent, int *percent_store);
#include "src/enc/webp_enc.c"
#undef WebPGetEncoderVersion
#undef WebPEncodingSetError
#undef WebPReportProgress
#undef WebPEncode

/* Into planes that are there already. */
#define WebPPictureAllocYUVA(picture) 1
#define WebPPictureHasTransparency dfv_WebPPictureHasTransparency
#define WebPPictureARGBToYUVADithered dfv_WebPPictureARGBToYUVADithered
#define WebPPictureARGBToYUVA dfv_WebPPictureARGBToYUVA
#define WebPPictureSharpARGBToYUVA dfv_WebPPictureSharpARGBToYUVA
#define WebPPictureSmartARGBToYUVA dfv_WebPPictureSmartARGBToYUVA
#define WebPPictureYUVAToARGB dfv_WebPPictureYUVAToARGB
#define WebPPictureImportBGR dfv_WebPPictureImportBGR
#define WebPPictureImportBGRA dfv_WebPPictureImportBGRA
#define WebPPictureImportBGRX dfv_WebPPictureImportBGRX
#define WebPPictureImportRGB dfv_WebPPictureImportRGB
#define WebPPictureImportRGBA dfv_WebPPictureImportRGBA
#define WebPPictureImportRGBX dfv_WebPPictureImportRGBX
#include "src/enc/picture_csp_enc.c"
#undef WebPPictureAllocYUVA
#undef WebPPictureImportRGB

/* ---- in pieces ----------------------------------------------------------- */

/* A row's symbols, counted. libwebp has a counter for each of its yes-or-no
 * questions, asked so often and answered yes so often, and halves it when it is
 * full; what is left in the end hangs on the answers' order. So a row keeps
 * the answers to each question as bits, and `dfv_webp_tally` adds them up. */
#define QUESTIONS (NUM_TYPES * NUM_BANDS * NUM_CTX * NUM_PROBAS)
typedef struct {
    uint64_t bits;        /* the last n % 64 answers */
    uint32_t n;
    uint32_t first, last; /* of the blocks with those before */
} Answers;
typedef struct {
    uint64_t bits[7];
    uint32_t next;
} Block;
typedef struct {
    Answers to[QUESTIONS];
    Block *block;
    uint32_t blocks, size;
    int skipped;          /* macroblocks without levels */
    int failed;
} Counted;

/* What one thread has to itself. */
typedef struct {
    VP8EncIterator it;    /* (first: see count_block) */
    Counted *counted;
    int alphas[MAX_ALPHA + 1];
    int alpha, uv_alpha;
    uint32_t *nz; /* mb_w + 1 */
} Worker;

typedef struct {
    WebPConfig config;
    WebPPicture picture;
    VP8Encoder *enc;
    VP8EncIterator count;
    /* The levels of every macroblock (DC, 16 luma, 8 chroma blocks of 16),
     * in memory of the caller's. */
    int16_t *levels;
    /* Which of its blocks have levels, as libwebp notes it for the
     * neighbours: (mb_h + 1) rows of mb_w + 1, the first row and column 0. */
    uint32_t *nz;
    Counted **counted; /* a row's, until it is added up */
    int workers;
    Worker *worker;
    /* The bytes before the symbols. */
    uint8_t *head;
    size_t head_size;
    int head_parts;
} Dfv;

#define LEVELS (25 * 16)
/* The levels as the functions that take a VP8ModeScore read them. */
static const VP8ModeScore *score_of(const int16_t *levels) {
    return (const VP8ModeScore *) ((const char *) levels - offsetof(VP8ModeScore, y_dc_levels));
}

static void start_row(const Dfv *const s, VP8EncIterator *const it, int y) {
    VP8IteratorSetRow(it, y);
    VP8IteratorSetCountDown(it, s->enc->mb_w * s->enc->mb_h);
}

/* `step`: 3, or 4 with the opacity: then the colours are weighted by it, and
 * what can't be seen is made smooth, as WebPEncode has both. (Rows from a
 * multiple of 8 on.) */
int dfv_webp_yuv(const uint8_t *rgb, int step, size_t stride, int w, int rows, uint8_t *y, uint8_t *u, uint8_t *v, int y_stride, int uv_stride) {
    WebPPicture p;
    memset(&p, 0, sizeof(p));
    p.width = w;
    p.height = rows;
    p.y = y;
    p.u = u;
    p.v = v;
    p.y_stride = y_stride;
    p.uv_stride = uv_stride;
    if (step == 3) return ImportYUVAFromRGBA(rgb, rgb + 1, rgb + 2, NULL, 3, (int) stride, 0.f, 0, &p);
    p.a = (uint8_t *) malloc((size_t) w * rows);
    p.a_stride = w;
    const int ok = p.a && ImportYUVAFromRGBA(rgb, rgb + 1, rgb + 2, rgb + 3, 4, (int) stride, 0.f, 0, &p);
    if (ok && (p.colorspace & WEBP_CSP_ALPHA_BIT)) WebPCleanupTransparentArea(&p);
    free(p.a);
    return ok;
}

static void forget(Counted *const c) {
    if (c) free(c->block);
    free(c);
}

void dfv_webp_close(Dfv *const s) {
    if (!s) return;
    if (s->worker) {
        for (int i = 0; i < s->workers; i++) free(s->worker[i].nz);
    }
    if (s->counted) {
        for (int y = 0; y < s->enc->mb_h; y++) forget(s->counted[y]);
    }
    DeleteVP8Encoder(s->enc);
    free(s->counted);
    free(s->worker);
    free(s->nz);
    free(s->head);
    free(s);
}

/* The encoder for planes that need not be filled yet, with `levels` for LEVELS
 * numbers a macroblock. NULL without memory, or `*error` says what
 * libwebp has against it. */
Dfv *dfv_webp_open(int w, int h, float quality, int method, uint8_t *y, uint8_t *u, uint8_t *v, int y_stride, int uv_stride,
                   int16_t *levels, int workers, int *error) {
    *error = VP8_ENC_ERROR_OUT_OF_MEMORY;
    Dfv *const s = (Dfv *) calloc(1, sizeof(*s));
    if (!s) return NULL;
    WebPPicture *const p = &s->picture;
    if (!WebPConfigPreset(&s->config, WEBP_PRESET_DEFAULT, quality) || !WebPPictureInit(p)) {
        *error = VP8_ENC_ERROR_INVALID_CONFIGURATION;
        goto Failed;
    }
    s->config.method = method;
    p->width = w;
    p->height = h;
    p->y = y;
    p->u = u;
    p->v = v;
    p->y_stride = y_stride;
    p->uv_stride = uv_stride;
    /* The pieces are for this way through the encoder alone. */
    if (!WebPValidateConfig(&s->config) || method != 2 || s->config.pass != 1 || s->config.segments < 2) {
        *error = VP8_ENC_ERROR_INVALID_CONFIGURATION;
        goto Failed;
    }
    if (w > WEBP_MAX_DIMENSION || h > WEBP_MAX_DIMENSION || w <= 0 || h <= 0) {
        *error = VP8_ENC_ERROR_BAD_DIMENSION;
        goto Failed;
    }
    WebPInitConvertARGBToYUV();
    InitGammaTables();
    s->enc = InitVP8Encoder(&s->config, p);
    if (!s->enc) goto Failed;
    s->levels = levels;
    const size_t mb_w = s->enc->mb_w, mb_h = s->enc->mb_h;
    s->nz = (uint32_t *) calloc((mb_w + 1) * (mb_h + 1), sizeof(*s->nz));
    s->counted = (Counted **) calloc(mb_h, sizeof(*s->counted));
    s->worker = (Worker *) calloc(workers, sizeof(*s->worker));
    if (!s->nz || !s->counted || !s->worker) goto Failed;
    s->workers = workers;
    for (int i = 0; i < workers; i++) {
        s->worker[i].nz = (uint32_t *) calloc(mb_w + 1, sizeof(*s->nz));
        if (!s->worker[i].nz) goto Failed;
        VP8IteratorInit(s->enc, &s->worker[i].it);
    }
    *error = VP8_ENC_OK;
    return s;
Failed:
    dfv_webp_close(s);
    return NULL;
}

/* Its two rows of pixels above must be there too. */
void dfv_webp_analyse(Dfv *const s, int worker, int row) {
    Worker *const w = &s->worker[worker];
    uint8_t tmp[32 + WEBP_ALIGN_CST];
    uint8_t *const scratch = (uint8_t *) WEBP_ALIGN(tmp);
    start_row(s, &w->it, row);
    do {
        /* As DoSegmentsJob. */
        VP8IteratorImport(&w->it, scratch);
        MBAnalyze(&w->it, w->alphas, &w->alpha, &w->uv_alpha);
        VP8IteratorNext(&w->it);
    } while (w->it.x > 0);
}

/* After the last row's analysis, as VP8EncAnalyze ends and StatLoop begins. */
void dfv_webp_segments(Dfv *const s) {
    VP8Encoder *const enc = s->enc;
    int alphas[MAX_ALPHA + 1] = {0};
    int alpha = 0, uv_alpha = 0;
    const int total = enc->mb_w * enc->mb_h;
    for (int i = 0; i < s->workers; i++) {
        const Worker *const w = &s->worker[i];
        for (int a = 0; a <= MAX_ALPHA; a++) alphas[a] += w->alphas[a];
        alpha += w->alpha;
        uv_alpha += w->uv_alpha;
    }
    enc->alpha = alpha / total;
    enc->uv_alpha = uv_alpha / total;
    AssignSegments(enc, alphas);
    ResetTokenStats(enc);
    SetLoopParams(enc, s->config.quality);
    /* (The analysis never touched these.) */
    VP8IteratorInit(enc, &s->count);
}

/* Macroblocks x0 to x1 of a row, which one worker takes from the left to the
 * right; the row above must be done up to x1 (its last one more). */
void dfv_webp_choose(Dfv *const s, int worker, int row, int x0, int x1) {
    VP8Encoder *const enc = s->enc;
    VP8EncIterator *const it = &s->worker[worker].it;
    const size_t across = enc->mb_w + 1;
    const uint32_t dc = 1 << 24;
    if (x0 == 0) start_row(s, it, row);
    for (int x = x0; x < x1; x++) {
        VP8ModeScore info;
        VP8IteratorImport(it, NULL);
        VP8Decimate(it, &info, RD_OPT_NONE);
        memcpy(s->levels + LEVELS * ((size_t) row * enc->mb_w + x), info.y_dc_levels, LEVELS * sizeof(*s->levels));
        VP8IteratorSaveBoundary(it);
        /* (Without a DC block the one above still counts.) */
        uint32_t *const nz = s->nz + (row + 1) * across + x + 1;
        *nz = it->mb->type == 1 ? info.nz : (info.nz & (dc - 1)) | (*(nz - across) & dc);
        if (x + 1 < enc->mb_w) VP8IteratorNext(it);
    }
}

/* 64 more answers, put away. */
static void keep(Counted *const c, Answers *const a) {
    const uint32_t i = (a->n / 64 - 1) % 7;
    if (i == 0) {
        if (c->blocks == c->size) {
            const uint32_t size = c->size + c->size / 2 + 512;
            Block *const block = c->failed ? NULL : (Block *) realloc(c->block, size * sizeof(*block));
            if (!block) {
                c->failed = 1;
                return;
            }
            c->block = block;
            c->size = size;
        }
        if (a->n == 64) a->first = c->blocks;
        else c->block[a->last].next = c->blocks;
        a->last = c->blocks++;
    }
    if (!c->failed) c->block[a->last].bits[i] = a->bits;
}

/* VP8RecordCoeffs, with the answers noted instead of added up. */
static int count_block(VP8EncIterator *const it, int ctx, const VP8Residual *const res) {
    Counted *const c = ((Worker *) it)->counted;
    const proba_t *const first = &it->enc->proba.stats[0][0][0][0];
    Answers *to;
    int n = res->first;
#define BAND(n, ctx) (c->to + (&res->stats[n][ctx][0] - first))
#define ASK(bit, i) do { Answers *const a = to + (i); a->bits = a->bits << 1 | (bit); if ((++a->n & 63) == 0) keep(c, a); } while (0)
    to = BAND(n, ctx);
    if (res->last < 0) {
        ASK(0, 0);
        return 0;
    }
    while (n <= res->last) {
        int v;
        ASK(1, 0);
        while ((v = res->coeffs[n++]) == 0) {
            ASK(0, 1);
            to = BAND(VP8EncBands[n], 0);
        }
        ASK(1, 1);
        if (v == 1 || v == -1) {
            ASK(0, 2);
            to = BAND(VP8EncBands[n], 1);
        } else {
            ASK(1, 2);
            v = abs(v);
            ASK(v > 4, 3);
            if (v <= 4) {
                ASK(v != 2, 4);
                if (v != 2) ASK(v == 4, 5);
            } else {
                ASK(v > 10, 6);
                if (v <= 10) {
                    ASK(v > 6, 7);
                } else {
                    ASK(v >= 3 + (8 << 2), 8);
                    if (v < 3 + (8 << 2)) ASK(v >= 3 + (8 << 1), 9);
                    else ASK(v >= 3 + (8 << 3), 10);
                }
            }
            to = BAND(VP8EncBands[n], 2);
        }
    }
    if (n < 16) ASK(0, 0);
    return 1;
#undef ASK
#undef BAND
}

/* 0 without memory. */
int dfv_webp_count(Dfv *const s, int worker, int row) {
    VP8Encoder *const enc = s->enc;
    Worker *const w = &s->worker[worker];
    VP8EncIterator *const it = &w->it;
    const size_t across = enc->mb_w + 1;
    const int16_t *levels = s->levels + LEVELS * ((size_t) row * enc->mb_w);
    Counted *const c = (Counted *) calloc(1, sizeof(*c));
    if (!c) return 0;
    w->counted = c;
    start_row(s, it, row);
    memcpy(w->nz, s->nz + row * across, across * sizeof(*w->nz));
    it->nz = w->nz + 1;
    for (int x = 0; x < enc->mb_w; x++, levels += LEVELS) {
        c->skipped += it->mb->skip;
        RecordResiduals(it, score_of(levels));
        it->mb++;
        it->nz++;
    }
    s->counted[row] = c;
    return !c->failed;
}

static int ones(uint64_t v) {
    v -= (v >> 1) & 0x5555555555555555u;
    v = (v & 0x3333333333333333u) + ((v >> 2) & 0x3333333333333333u);
    return (int) ((((v + (v >> 4)) & 0x0f0f0f0f0f0f0f0fu) * 0x0101010101010101u) >> 56);
}

/* As VP8RecordStats counts `n` answers, the first in the top bit. */
static proba_t add_up(proba_t p, uint64_t bits, uint32_t n) {
    uint32_t asked = p >> 16, yes = p & 0xffff;
    const uint32_t left = 0xfffe - asked;
    if (n > left) {
        if (left > 0) {
            yes += ones(bits >> (64 - left));
            bits <<= left;
        }
        n -= left;
        asked = 0x7fff;
        yes = (yes + 1) >> 1;
    }
    return (asked + n) << 16 | (yes + ones(bits));
}

void dfv_webp_tally(Dfv *const s, int row) {
    VP8EncProba *const proba = &s->enc->proba;
    Counted *const c = s->counted[row];
    proba_t *p = &proba->stats[0][0][0][0];
    for (int q = 0; q < QUESTIONS; q++, p++) {
        const Answers *const a = &c->to[q];
        if (a->n == 0) continue;
        const Block *block = c->block + a->first;
        for (uint32_t i = 0; i < a->n / 64; i++) {
            *p = add_up(*p, block->bits[i % 7], 64);
            if (i % 7 == 6 && i + 1 < a->n / 64) block = c->block + block->next;
        }
        if (a->n % 64) *p = add_up(*p, a->bits << (64 - a->n % 64), a->n % 64);
    }
    proba->nb_skip += c->skipped;
    s->counted[row] = NULL;
    forget(c);
}

/* After the last row's tally, as StatLoop ends (and only so if there is a map
 * of segments: libwebp takes "no bits for the modes", which method 2 never
 * counts, for "stopped", and stays with the probabilities it began with). */
void dfv_webp_settle(Dfv *const s) {
    VP8Encoder *const enc = s->enc;
    if (enc->segment_hdr.size != 0) {
        FinalizeSkipProba(enc);
        FinalizeTokenProbas(&enc->proba);
    }
    VP8AdjustFilterStrength(&s->count);
}

static int head_write(const uint8_t *data, size_t size, const WebPPicture *picture) {
    Dfv *const s = (Dfv *) picture->custom_ptr;
    /* RIFF's header, the chunk's, the frame's, the modes; then padding. */
    if (++s->head_parts > 4) return 1;
    uint8_t *const head = (uint8_t *) realloc(s->head, s->head_size + size);
    if (!head) return WebPEncodingSetError(picture, VP8_ENC_ERROR_OUT_OF_MEMORY);
    memcpy(head + s->head_size, data, size);
    s->head = head;
    s->head_size += size;
    return 1;
}

/* The frame up to the symbols, with 20 bytes of RIFF headers before it that
 * don't know the size yet. Once; 0 or libwebp's error. */
int dfv_webp_head(Dfv *const s, const uint8_t **head, size_t *size) {
    s->picture.writer = head_write;
    s->picture.custom_ptr = s;
    const int ok = VP8EncWrite(s->enc);
    *head = s->head;
    *size = s->head_size;
    return ok ? VP8_ENC_OK : s->picture.error_code != VP8_ENC_OK ? s->picture.error_code : VP8_ENC_ERROR_BAD_WRITE;
}

static void code_row(Dfv *const s, Worker *const w, Bits *const b, int row, int x0) {
    VP8Encoder *const enc = s->enc;
    VP8EncIterator *const it = &w->it;
    const uint32_t *const done = s->nz + (size_t) (row + 1) * (enc->mb_w + 1);
    const int16_t *levels = s->levels + LEVELS * ((size_t) row * enc->mb_w + x0);
    const int dont_use_skip = !enc->proba.use_skip_proba;
    start_row(s, it, row);
    it->mb += x0;
    it->nz = w->nz + 1 + x0;
    if (x0 > 0) {
        /* The neighbour's; the DC's from the last one that had any. */
        w->nz[x0] = done[x0];
        for (int x = x0 - 1; x >= 0; x--) {
            if (it->mb[x - x0].type == 1) {
                it->left_nz[8] = (done[x + 1] >> 24) & 1;
                break;
            }
        }
    }
    for (int x = x0; x < enc->mb_w; x++, levels += LEVELS) {
        /* As VP8EncLoop. */
        if (!it->mb->skip || dont_use_skip) {
            CodeResiduals((VP8BitWriter *) b, it, score_of(levels));
        } else {
            ResetAfterSkip(it);
        }
        it->mb++;
        it->nz++;
    }
}

/* The macroblocks a part's coder begins before its first row. */
#define EARLY 48

/* The symbols of the rows y0 to y1 into *buf, for dfv_webp_free: a number of
 * 8 + *doubled bits, from the top. `range`: the one to begin with, 0 if it
 * isn't known; the one it began with comes back in it. Returns the range at
 * the end, 0 without memory. */
uint32_t dfv_webp_code(Dfv *const s, int worker, int y0, int y1, uint32_t *range, uint8_t **buf, uint64_t *doubled) {
    Worker *const w = &s->worker[worker];
    const size_t across = s->enc->mb_w + 1;
    Bits b;
    memset(&b, 0, sizeof(b));
    if (y0 == 0) {
        *range = 255;
    } else if (*range == 0) {
        const int x0 = s->enc->mb_w > EARLY ? s->enc->mb_w - EARLY : 0;
        b.range = 255;
        memcpy(w->nz, s->nz + (size_t) (y0 - 1) * across, across * sizeof(*w->nz));
        code_row(s, w, &b, y0 - 1, x0);
        *range = b.range;
        b.low = b.doubled = b.pos = 0;
        b.n = 0;
    }
    b.range = *range;
    memcpy(w->nz, s->nz + (size_t) y0 * across, across * sizeof(*w->nz));
    for (int y = y0; y < y1; y++) code_row(s, w, &b, y, 0);
    /* What is left, 8 + n bits, at the top of 64. */
    if (!b.failed) bits_room(&b);
    if (b.failed) {
        free(b.buf);
        *buf = NULL;
        return 0;
    }
    b.low <<= 56 - b.n;
    for (int i = 0; i < 8; i++) b.buf[b.pos + i] = (uint8_t) (b.low >> (56 - 8 * i));
    *buf = b.buf;
    *doubled = b.doubled;
    return b.range;
}

/* ---- without loss -------------------------------------------------------- */

/* Rows of RGB as WebPPictureImportRGB packs them. */
void dfv_webp_argb(const uint8_t *rgb, size_t stride, int w, int rows, uint32_t *argb) {
    VP8LDspInit();
    WebPInitAlphaProcessing();
    for (int y = 0; y < rows; y++) WebPPackRGB(rgb + y * stride, rgb + y * stride + 1, rgb + y * stride + 2, w, 3, argb + (size_t) y * w);
}

/* The same file as libvips has libwebp make it, for the tests alone. */
int dfv_webp_reference(const uint8_t *rgb, size_t stride, int w, int h, int lossless, float quality, int method, WebPWriterFunction write, void *user) {
    WebPConfig config;
    WebPPicture p;
    if (!WebPConfigPreset(&config, WEBP_PRESET_DEFAULT, quality) || !WebPPictureInit(&p)) return VP8_ENC_ERROR_INVALID_CONFIGURATION;
    config.lossless = lossless;
    config.method = method;
    p.use_argb = lossless;
    p.width = w;
    p.height = h;
    p.writer = write;
    p.custom_ptr = user;
    const int ok = WebPPictureImportRGB(&p, rgb, (int) stride) && WebPEncode(&config, &p);
    WebPPictureFree(&p);
    return ok ? VP8_ENC_OK : p.error_code != VP8_ENC_OK ? p.error_code : VP8_ENC_ERROR_OUT_OF_MEMORY;
}
