/* OpenJPEG for the engine (dfv_engine/src/rare/jp2): OpenJPEG reads the
 * markers and the packets of a codestream, and hands over each tile as plain
 * lists: where its bands and code blocks lie, and which bytes belong to each.
 * The engine decodes them itself, on its own threads.
 *
 * Compiled with OpenJPEG's own sources, whose structs it reads. The structs
 * here are declared again in clib/openjpeg.rs, and compared by
 * tests/clib.rs through `dfv_opj_layout`. */
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include "opj_includes.h"

/* OpenJPEG's t2.c once more, its loop over a tile's packets with two ways out.
 * OpenJPEG goes on when the tile's data has run out, packet after packet that
 * holds nothing, for as many as the header promises: up to 2^50, of a file of
 * 300 bytes. And it can't be stopped. */
typedef struct {
    opj_t2_t t2; /* first: OpenJPEG hands on the address of this one */
    const int32_t *stop;
} dfv_t2;

/* Every packet takes a byte at least, of its header, which may lie apart from the data (PPM, PPT). */
static OPJ_UINT32 header_bytes(const opj_cp_t *cp, const opj_tcp_t *tcp, OPJ_UINT32 left) {
    return cp->ppm ? cp->ppm_len : tcp->ppt ? tcp->ppt_len : left;
}

static OPJ_BOOL goes_on(const opj_t2_t *t2, const opj_tcp_t *tcp, OPJ_UINT32 left) {
    return !__atomic_load_n(((const dfv_t2 *)t2)->stop, __ATOMIC_RELAXED) && header_bytes(t2->cp, tcp, left) > 0;
}

#define opj_t2_create dfv_t2_create
#define opj_t2_destroy dfv_t2_destroy
#define opj_t2_encode_packets dfv_t2_encode_packets
#define opj_t2_decode_packets dfv_t2_decode_packets
#define opj_pi_next(pi) (goes_on(p_t2, l_tcp, p_max_len) && opj_pi_next(pi))
#include "t2.c"
#undef opj_pi_next

/* A component of a tile, on its own grid. */
typedef struct {
    int32_t x0, y0, x1, y1;
    uint32_t resolutions;
    uint32_t reversible;
    uint32_t block_style;
    uint32_t block_w, block_h;  /* exponents */
    int32_t roi_shift;
    int32_t level_shift;
    uint32_t bands;             /* of `dfv_opj_band` */
} dfv_opj_comp;

typedef struct {
    int32_t x0, y0, x1, y1;
    uint32_t orient;            /* 0 LL, 1 HL, 2 LH, 3 HH */
    uint32_t block_w, block_h;  /* exponents of the grid its blocks lie on */
    int32_t bitplanes;
    float step;
    uint32_t blocks;            /* of `dfv_opj_block` */
} dfv_opj_band;

/* A code block that has data. */
typedef struct {
    int32_t x0, y0, x1, y1;
    uint32_t bitplanes;
    uint32_t segments, chunks;
} dfv_opj_block;

typedef struct {
    uint32_t len, passes;
} dfv_opj_segment;

/* Bytes of the tile's data. */
typedef struct {
    uint32_t at, len;
} dfv_opj_chunk;

typedef struct {
    int32_t x0, y0, x1, y1;     /* on the reference grid */
    uint32_t index;
    uint32_t mct;               /* 0 none, 1 the usual one, 2 of the file's own */
    uint32_t comps, bands, blocks, segments, chunks;
} dfv_opj_tile;

size_t dfv_opj_layout(size_t *const out) {
    const size_t v[] = {
        sizeof(dfv_opj_comp), offsetof(dfv_opj_comp, bands), sizeof(dfv_opj_band), offsetof(dfv_opj_band, step),
        sizeof(dfv_opj_block), offsetof(dfv_opj_block, segments), sizeof(dfv_opj_segment), sizeof(dfv_opj_chunk),
        sizeof(dfv_opj_tile), offsetof(dfv_opj_tile, chunks),
        sizeof(opj_tcp_t), sizeof(opj_tccp_t), sizeof(opj_tcd_precinct_t), sizeof(opj_tcd_cblk_dec_t),
    };
    for (size_t i = 0; i < sizeof(v) / sizeof(*v); i++) out[i] = v[i];
    return sizeof(v) / sizeof(*v);
}

static opj_j2k_t *j2k_of(opj_codec_t *codec) {
    return (opj_j2k_t *)((opj_codec_private_t *)codec)->m_codec;
}

typedef struct {
    dfv_opj_comp *comps;
    dfv_opj_band *bands;
    dfv_opj_block *blocks;
    dfv_opj_segment *segments;
    dfv_opj_chunk *chunks;
} lists;

/* Goes through the tile that lies ready; counts what there is, and writes it
 * down where `to` is given. */
static void walk(const opj_j2k_t *j2k, dfv_opj_tile *count, const lists *to) {
    const opj_tcd_t *tcd = j2k->m_tcd;
    const opj_tcd_tile_t *tile = tcd->tcd_image->tiles;
    const opj_tcp_t *tcp = &j2k->m_cp.tcps[count->index];
    count->comps = count->bands = count->blocks = count->segments = count->chunks = 0;
    for (uint32_t c = 0; c < tile->numcomps; c++) {
        const opj_tcd_tilecomp_t *tilec = &tile->comps[c];
        const opj_tccp_t *tccp = &tcp->tccps[c];
        const uint32_t bands_before = count->bands;
        for (uint32_t r = 0; r < tilec->numresolutions; r++) {
            const opj_tcd_resolution_t *res = &tilec->resolutions[r];
            const uint32_t less = r > 0;
            for (uint32_t b = 0; b < res->numbands; b++) {
                const opj_tcd_band_t *band = &res->bands[b];
                const uint32_t blocks_before = count->blocks;
                /* (An empty band's precincts are not to be looked at.) */
                const uint32_t precincts = band->x1 > band->x0 && band->y1 > band->y0 ? res->pw * res->ph : 0;
                for (uint32_t p = 0; p < precincts; p++) {
                    const opj_tcd_precinct_t *prc = &band->precincts[p];
                    for (uint32_t k = 0; k < prc->cw * prc->ch; k++) {
                        const opj_tcd_cblk_dec_t *cblk = &prc->cblks.dec[k];
                        if (cblk->corrupted || cblk->numchunks == 0 || cblk->real_num_segs == 0) continue;
                        if (to) {
                            to->blocks[count->blocks] = (dfv_opj_block){
                                cblk->x0, cblk->y0, cblk->x1, cblk->y1, cblk->numbps, cblk->real_num_segs, cblk->numchunks};
                            for (uint32_t s = 0; s < cblk->real_num_segs; s++) {
                                to->segments[count->segments + s] =
                                    (dfv_opj_segment){cblk->segs[s].len, cblk->segs[s].real_num_passes};
                            }
                            for (uint32_t s = 0; s < cblk->numchunks; s++) {
                                to->chunks[count->chunks + s] =
                                    (dfv_opj_chunk){(uint32_t)(cblk->chunks[s].data - tcp->m_data), cblk->chunks[s].len};
                            }
                        }
                        count->blocks++;
                        count->segments += cblk->real_num_segs;
                        count->chunks += cblk->numchunks;
                    }
                }
                if (to) {
                    to->bands[count->bands] = (dfv_opj_band){
                        band->x0, band->y0, band->x1, band->y1, band->bandno,
                        opj_uint_min(tccp->cblkw, tccp->prcw[r] - less), opj_uint_min(tccp->cblkh, tccp->prch[r] - less),
                        band->numbps, band->stepsize, count->blocks - blocks_before};
                }
                count->bands++;
            }
        }
        if (to) {
            to->comps[c] = (dfv_opj_comp){
                tilec->x0, tilec->y0, tilec->x1, tilec->y1, tilec->numresolutions, tccp->qmfbid == 1, tccp->cblksty,
                tccp->cblkw, tccp->cblkh, tccp->roishift, tccp->m_dc_level_shift, count->bands - bands_before};
        }
        count->comps++;
    }
}

/* Reads the next tile and its packets: 1 (`out` says how much there is of
 * it), 0 when there is none left, -1 for an error. When `*stop` is no longer
 * 0, no more packets are read. */
int dfv_opj_next_tile(opj_codec_t *codec, opj_stream_t *stream, const int32_t *stop, dfv_opj_tile *out) {
    opj_j2k_t *j2k = j2k_of(codec);
    opj_event_mgr_t *events = &((opj_codec_private_t *)codec)->m_event_mgr;
    OPJ_UINT32 index = 0, size = 0, comps = 0, read = 0;
    OPJ_BOOL go_on = OPJ_FALSE;
    memset(out, 0, sizeof(*out));
    if (!opj_read_tile_header(codec, stream, &index, &size, &out->x0, &out->y0, &out->x1, &out->y1, &comps, &go_on)) return -1;
    if (!go_on) return 0;
    out->index = index;
    opj_tcd_t *tcd = j2k->m_tcd;
    opj_tcp_t *tcp = &j2k->m_cp.tcps[index];
    out->mct = tcp->mct;
    if (!tcp->m_data) return 1; /* A tile without data. */
    /* As opj_tcd_decode_tile begins. */
    const opj_image_t *image = tcd->image;
    tcd->tcd_tileno = index;
    tcd->tcp = tcp;
    tcd->win_x0 = image->x0;
    tcd->win_y0 = image->y0;
    tcd->win_x1 = image->x1;
    tcd->win_y1 = image->y1;
    tcd->whole_tile_decoding = OPJ_TRUE;
    /* No precinct has more layers than there are bytes: OpenJPEG notes down
     * for every packet that may come whether it has. */
    const OPJ_UINT32 most = opj_uint_max(header_bytes(tcd->cp, tcp, tcp->m_data_size), 1);
    tcp->numlayers = opj_uint_min(tcp->numlayers, most);
    tcp->num_layers_to_decode = opj_uint_min(tcp->num_layers_to_decode, most);
    for (OPJ_UINT32 i = 0; tcp->POC && i <= tcp->numpocs; i++) tcp->pocs[i].layno1 = opj_uint_min(tcp->pocs[i].layno1, most);
    dfv_t2 t2 = {{tcd->image, tcd->cp}, stop};
    if (!opj_t2_decode_packets(tcd, &t2.t2, index, tcd->tcd_image->tiles, tcp->m_data, &read, tcp->m_data_size,
                               j2k->cstr_index, events)) return -1;
    walk(j2k, out, NULL);
    return 1;
}

/* Writes down the tile that dfv_opj_next_tile told of, whose counts must be
 * those of `tile`, and hands over its data (to dfv_opj_free). Then goes on to
 * where the next tile begins; 0 when that can't be found. */
int dfv_opj_take_tile(opj_codec_t *codec, opj_stream_t *stream, const dfv_opj_tile *tile, dfv_opj_comp *comps, dfv_opj_band *bands,
                      dfv_opj_block *blocks, dfv_opj_segment *segments, dfv_opj_chunk *chunks, uint8_t **data, size_t *size) {
    opj_j2k_t *j2k = j2k_of(codec);
    opj_event_mgr_t *events = &((opj_codec_private_t *)codec)->m_event_mgr;
    opj_tcp_t *tcp = &j2k->m_cp.tcps[tile->index];
    if (tile->comps) {
        const lists to = {comps, bands, blocks, segments, chunks};
        dfv_opj_tile again = *tile;
        walk(j2k, &again, &to);
    }
    *data = tcp->m_data;
    *size = tcp->m_data_size;
    tcp->m_data = NULL;
    tcp->m_data_size = 0;
    /* As opj_j2k_decode_tile ends. */
    opj_j2k_dec_t *dec = &j2k->m_specific_param.m_decoder;
    opj_stream_private_t *from = (opj_stream_private_t *)stream;
    dec->m_can_decode = 0;
    dec->m_state &= ~(OPJ_UINT32)J2K_STATE_DATA;
    if (opj_stream_get_number_byte_left(from) == 0 && dec->m_state == J2K_STATE_NEOC) return 1;
    if (dec->m_state != J2K_STATE_EOC) {
        OPJ_BYTE bytes[2];
        OPJ_UINT32 marker = 0;
        if (opj_stream_read_data(from, bytes, 2, events) != 2) {
            dec->m_state = J2K_STATE_NEOC;
            return 0;
        }
        opj_read_bytes(bytes, &marker, 2);
        if (marker == J2K_MS_EOC) {
            j2k->m_current_tile_number = 0;
            dec->m_state = J2K_STATE_EOC;
        } else if (marker != J2K_MS_SOT) {
            dec->m_state = J2K_STATE_NEOC;
            return 0;
        }
    }
    return 1;
}

void dfv_opj_free(void *p) {
    opj_free(p);
}

/* (In ht_dec.c; no header has it.) */
OPJ_BOOL opj_t1_ht_decode_cblk(opj_t1_t *t1, opj_tcd_cblk_dec_t *cblk, OPJ_UINT32 orient, OPJ_UINT32 roishift, OPJ_UINT32 cblksty,
                               opj_event_mgr_t *p_manager, opj_mutex_t *p_manager_mutex, OPJ_BOOL check_pterm);

/* High-throughput code blocks (part 15), one at a time with a handle of the thread's own. */
void *dfv_opj_ht_create(void) {
    return opj_t1_create(OPJ_FALSE);
}

void dfv_opj_ht_destroy(void *t1) {
    opj_t1_destroy((opj_t1_t *)t1);
}

/* Decodes `data` into `w` x `h` numbers in the handle, twice the coefficients
 * as OpenJPEG has them; null when it can't. `segments` are at most two. */
const int32_t *dfv_opj_ht_decode(void *handle, uint8_t *data, uint32_t len, const dfv_opj_segment *segments, uint32_t count,
                                 uint32_t w, uint32_t h, uint32_t bitplanes, uint32_t most, uint32_t style) {
    opj_t1_t *t1 = (opj_t1_t *)handle;
    opj_event_mgr_t events;
    opj_tcd_seg_t segs[2];
    opj_tcd_seg_data_chunk_t chunk = {data, len};
    opj_tcd_cblk_dec_t cblk;
    memset(&events, 0, sizeof(events));
    opj_set_default_event_handler(&events);
    memset(segs, 0, sizeof(segs));
    memset(&cblk, 0, sizeof(cblk));
    if (count > 2) return NULL;
    for (uint32_t i = 0; i < count; i++) {
        segs[i].len = segments[i].len;
        segs[i].numpasses = segs[i].real_num_passes = segments[i].passes;
    }
    cblk.segs = segs;
    cblk.chunks = &chunk;
    cblk.x1 = (OPJ_INT32)w;
    cblk.y1 = (OPJ_INT32)h;
    cblk.Mb = most;
    cblk.numbps = bitplanes;
    cblk.numsegs = cblk.real_num_segs = count;
    cblk.numchunks = cblk.numchunksalloc = 1;
    /* (So that it copies the data into a buffer of its own.) */
    t1->mustuse_cblkdatabuffer = OPJ_TRUE;
    if (!opj_t1_ht_decode_cblk(t1, &cblk, 0, 0, style, &events, NULL, OPJ_FALSE)) return NULL;
    return t1->data;
}
