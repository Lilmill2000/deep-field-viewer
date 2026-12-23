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

/* What the walks over the packets of a file's tiles may still do. */
typedef struct {
    const int32_t *stop;  /* no more once this isn't 0 */
    uint64_t blocks;      /* questions whether a code block comes in yet */
    uint64_t segments;    /* runs of a code block's bytes, each noted down */
} dfv_opj_limits;

/* OpenJPEG's t2.c once more, its loop over a tile's packets with ways out.
 * OpenJPEG goes on when the tile's data has run out, packet after packet that
 * holds nothing, for as many as the header promises: up to 2^50, of a file of
 * 300 bytes. And it can't be stopped. */
typedef struct {
    opj_t2_t t2; /* first: OpenJPEG hands on the address of this one */
    dfv_opj_limits *limits;
} dfv_t2;

/* Every packet takes a byte at least, of its header, which may lie apart from the data (PPM, PPT). */
static OPJ_UINT32 header_bytes(const opj_cp_t *cp, const opj_tcp_t *tcp, OPJ_UINT32 left) {
    return cp->ppm ? cp->ppm_len : tcp->ppt ? tcp->ppt_len : left;
}

static OPJ_BOOL goes_on(const opj_t2_t *t2, const opj_tcp_t *tcp, OPJ_UINT32 left) {
    const dfv_opj_limits *limits = ((const dfv_t2 *)t2)->limits;
    return !__atomic_load_n(limits->stop, __ATOMIC_RELAXED) && limits->blocks > 0 && header_bytes(t2->cp, tcp, left) > 0;
}

/* That a block comes in only with a later layer is said once, and then asked
 * again for every layer before that: no byte answers for it. */
static OPJ_BOOL one_block(const opj_t2_t *t2) {
    dfv_opj_limits *limits = ((const dfv_t2 *)t2)->limits;
    if (__atomic_load_n(limits->stop, __ATOMIC_RELAXED) || limits->blocks == 0) return OPJ_FALSE;
    limits->blocks--;
    return OPJ_TRUE;
}

static OPJ_BOOL one_segment(const opj_t2_t *t2) {
    dfv_opj_limits *limits = ((const dfv_t2 *)t2)->limits;
    return limits->segments > 0 && limits->segments-- > 0;
}

#define opj_t2_create dfv_t2_create
#define opj_t2_destroy dfv_t2_destroy
#define opj_t2_encode_packets dfv_t2_encode_packets
#define opj_t2_decode_packets dfv_t2_decode_packets
#define opj_pi_next(pi) (goes_on(p_t2, l_tcp, p_max_len) && opj_pi_next(pi))
/* (With 0, "no", from the block on that is the precinct's last.) */
#define opj_tgt_decode(bio, tree, leaf, threshold) \
    ((tree) != l_prc->incltree || one_block(p_t2) ? opj_tgt_decode(bio, tree, leaf, threshold) \
                                                  : (cblkno = l_nb_code_blocks - 1, 0))
/* (Of a new segment's passes; bits enough for a number that OpenJPEG refuses.) */
#define opj_uint_floorlog2(passes) (one_segment(p_t2) ? opj_uint_floorlog2(passes) : 64)
#include "t2.c"
#undef opj_pi_next
#undef opj_tgt_decode
#undef opj_uint_floorlog2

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

/* What a tile asks of OpenJPEG. */
typedef struct {
    double bytes;      /* of its lists */
    double precincts;  /* each has a packet at least, which takes a byte */
    double steps;      /* of the walk from a packet to the next, at most */
} dfv_opj_needs;

size_t dfv_opj_layout(size_t *const out) {
    const size_t v[] = {
        sizeof(dfv_opj_comp), offsetof(dfv_opj_comp, bands), sizeof(dfv_opj_band), offsetof(dfv_opj_band, step),
        sizeof(dfv_opj_block), offsetof(dfv_opj_block, segments), sizeof(dfv_opj_segment), sizeof(dfv_opj_chunk),
        sizeof(dfv_opj_tile), offsetof(dfv_opj_tile, chunks), sizeof(dfv_opj_needs), offsetof(dfv_opj_needs, steps),
        sizeof(dfv_opj_limits), offsetof(dfv_opj_limits, segments),
        /* What every tile takes once the main header is read (its index has
         * room for 100 markers), and every component of it. */
        sizeof(opj_tcp_t) + sizeof(opj_tile_index_t) + 100 * sizeof(opj_marker_info_t) +
            OPJ_J2K_MCT_DEFAULT_NB_RECORDS * sizeof(opj_mct_data_t) + OPJ_J2K_MCC_DEFAULT_NB_RECORDS * sizeof(opj_simple_mcc_decorrelation_data_t),
        sizeof(opj_tccp_t),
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

/* To be called when the main header has been read, before OpenJPEG copies
 * what it says for every tile. A colour transform of the file's own, which the
 * engine refuses, is a table of up to 64 KB, and a file may have hundreds. */
void dfv_opj_drop_transforms(opj_codec_t *codec) {
    opj_tcp_t *tcp = j2k_of(codec)->m_specific_param.m_decoder.m_default_tcp;
    for (OPJ_UINT32 i = 0; i < tcp->m_nb_mct_records; i++) {
        opj_free(tcp->m_mct_records[i].m_data);
        tcp->m_mct_records[i].m_data = NULL;
    }
    opj_free(tcp->m_mct_decoding_matrix);
    tcp->m_mct_decoding_matrix = NULL;
    tcp->m_nb_mct_records = tcp->m_nb_mcc_records = 0;
    tcp->m_nb_max_mct_records = OPJ_J2K_MCT_DEFAULT_NB_RECORDS;
    tcp->m_nb_max_mcc_records = OPJ_J2K_MCC_DEFAULT_NB_RECORDS;
}

/* OpenJPEG notes down where every marker lies, in lists that it copies for
 * each hundred more, and that nobody asks for: they begin anew. */
void dfv_opj_forget_markers(opj_codec_t *codec) {
    const opj_j2k_t *j2k = j2k_of(codec);
    opj_codestream_index_t *index = j2k->cstr_index;
    if (!index) return;
    index->marknum = 0;
    if (index->tile_index && j2k->m_current_tile_number < index->nb_of_tiles) {
        index->tile_index[j2k->m_current_tile_number].marknum = 0;
    }
}

/* To be called when a tile part is longer than what is left of the file, of
 * which OpenJPEG warns before it takes the memory for it: one byte more than
 * there is, so that it still finds it cut. */
void dfv_opj_cut_part(opj_codec_t *codec, opj_stream_t *stream) {
    j2k_of(codec)->m_specific_param.m_decoder.m_sot_length =
        (OPJ_UINT32)opj_stream_get_number_byte_left((opj_stream_private_t *)stream) + 1;
}

/* What tile `index` asks for, going by the headers read so far; `most`: bytes
 * there are for its packets. (opj_tcd_init_tile makes the lists;
 * opj_pi_create_decode the walk, with a note for every packet that may come.) */
void dfv_opj_count(opj_codec_t *codec, uint32_t index, uint32_t most, dfv_opj_needs *out) {
    const opj_j2k_t *j2k = j2k_of(codec);
    const opj_cp_t *cp = &j2k->m_cp;
    const opj_tcp_t *tcp = &cp->tcps[index];
    const opj_image_t *image = j2k->m_tcd->image;
    const OPJ_UINT32 tx = cp->tx0 + index % cp->tw * cp->tdx, ty = cp->ty0 + index / cp->tw * cp->tdy;
    const uint64_t x0 = opj_uint_max(tx, image->x0), x1 = opj_uint_min(opj_uint_adds(tx, cp->tdx), image->x1);
    const uint64_t y0 = opj_uint_max(ty, image->y0), y1 = opj_uint_min(opj_uint_adds(ty, cp->tdy), image->y1);
    const double per_block = sizeof(opj_tcd_cblk_dec_t) + OPJ_J2K_DEFAULT_NB_SEGS * sizeof(opj_tcd_seg_t) + 3 * sizeof(opj_tgt_node_t) + 32;
    const double per_precinct = sizeof(opj_tcd_precinct_t) + 2 * sizeof(opj_tgt_tree_t) + 64;
    const double changes = tcp->POC ? tcp->numpocs : 0;
    const double layers = opj_uint_min(tcp->numlayers, tcp->m_data ? opj_uint_min(most, header_bytes(cp, tcp, tcp->m_data_size)) : most);
    double deepest = 0, largest = 0;
    uint64_t apart_x = UINT64_MAX, apart_y = UINT64_MAX;
    memset(out, 0, sizeof(*out));
#define DOWN(v, by) ((v) >> (by))
#define UP(v, by) (((v) + ((uint64_t)1 << (by)) - 1) >> (by))
    for (OPJ_UINT32 c = 0; c < image->numcomps; c++) {
        const opj_tccp_t *tccp = &tcp->tccps[c];
        const uint64_t dx = image->comps[c].dx, dy = image->comps[c].dy;
        const uint64_t cx0 = (x0 + dx - 1) / dx, cx1 = (x1 + dx - 1) / dx, cy0 = (y0 + dy - 1) / dy, cy1 = (y1 + dy - 1) / dy;
        deepest = opj_uint_max((OPJ_UINT32)deepest, tccp->numresolutions);
        out->bytes += (changes + 1) * (sizeof(opj_pi_comp_t) + 32 + tccp->numresolutions * sizeof(opj_pi_resolution_t));
        for (OPJ_UINT32 r = 0; r < tccp->numresolutions; r++) {
            const OPJ_UINT32 down = tccp->numresolutions - 1 - r, pdx = tccp->prcw[r], pdy = tccp->prch[r], less = r > 0;
            const uint64_t rx0 = UP(cx0, down), rx1 = UP(cx1, down), ry0 = UP(cy0, down), ry1 = UP(cy1, down);
            apart_x = dx << (pdx + down) < apart_x ? dx << (pdx + down) : apart_x;
            apart_y = dy << (pdy + down) < apart_y ? dy << (pdy + down) : apart_y;
            if (rx0 == rx1 || ry0 == ry1) continue;
            const double precincts = (double)(UP(rx1, pdx) - DOWN(rx0, pdx)) * (double)(UP(ry1, pdy) - DOWN(ry0, pdy));
            /* (A band is half as wide and high; its blocks lie inside a precinct.) */
            const OPJ_UINT32 bw = less + opj_uint_min(tccp->cblkw, pdx - less), bh = less + opj_uint_min(tccp->cblkh, pdy - less);
            const double blocks = (double)(UP(rx1, bw) - DOWN(rx0, bw)) * (double)(UP(ry1, bh) - DOWN(ry0, bh));
            out->bytes += (less ? 3 : 1) * (precincts * per_precinct + blocks * per_block);
            out->precincts += precincts;
            largest = precincts > largest ? precincts : largest;
        }
    }
#undef UP
#undef DOWN
    const double each = deepest * image->numcomps, packets = (layers + 1) * each * largest;
    const double places = ((double)((x1 - x0) / apart_x) + 2) * ((double)((y1 - y0) / apart_y) + 2);
    out->bytes += 2 * packets;
    out->steps = (changes + 1) * each * (places > layers ? places : layers) + changes * packets;
}

/* OpenJPEG keeps the lists of a tile for the next, and they only grow: from
 * here on new ones. */
static OPJ_BOOL new_lists(opj_j2k_t *j2k) {
    opj_tcd_t *tcd = opj_tcd_create(OPJ_TRUE);
    if (!tcd) return OPJ_FALSE;
    if (!opj_tcd_init(tcd, j2k->m_tcd->image, &j2k->m_cp, j2k->m_tp)) {
        opj_tcd_destroy(tcd);
        return OPJ_FALSE;
    }
    opj_tcd_destroy(j2k->m_tcd);
    j2k->m_tcd = tcd;
    return OPJ_TRUE;
}

/* Reads the next tile's headers and its data, all its parts: 1 (`out` says
 * which it is and where it lies; `comps` is 0 when it has no data), 0 when
 * there is none left, -1 for an error. */
int dfv_opj_next_tile(opj_codec_t *codec, opj_stream_t *stream, dfv_opj_tile *out) {
    opj_j2k_t *j2k = j2k_of(codec);
    opj_event_mgr_t *events = &((opj_codec_private_t *)codec)->m_event_mgr;
    opj_tcd_tile_t *tile = j2k->m_tcd->tcd_image->tiles;
    const OPJ_UINT32 comps = tile->numcomps;
    OPJ_UINT32 none = 0;
    OPJ_BOOL go_on = OPJ_FALSE;
    memset(out, 0, sizeof(*out));
    /* (No lists of its components yet: dfv_opj_count tells first what they take.) */
    tile->numcomps = 0;
    const OPJ_BOOL read = opj_j2k_read_tile_header(j2k, &out->index, NULL, &out->x0, &out->y0, &out->x1, &out->y1, &none, &go_on,
                                                   (opj_stream_private_t *)stream, events);
    tile->numcomps = comps;
    if (!read) return -1;
    if (!go_on) return 0;
    const opj_tcp_t *tcp = &j2k->m_cp.tcps[out->index];
    out->mct = tcp->mct;
    out->comps = tcp->m_data ? comps : 0;
    return 1;
}

/* Makes the lists of the tile that dfv_opj_next_tile told of; `anew`: those
 * of the tiles before it go first. 0: an error. (A gigabyte of them takes a
 * second, and nothing can stop it.) */
int dfv_opj_make_lists(opj_codec_t *codec, uint32_t index, int anew) {
    opj_j2k_t *j2k = j2k_of(codec);
    opj_event_mgr_t *events = &((opj_codec_private_t *)codec)->m_event_mgr;
    if ((!anew || new_lists(j2k)) && opj_tcd_init_decode_tile(j2k->m_tcd, index, events)) return 1;
    /* (OpenJPEG's own words: not all of its failures have some.) */
    opj_event_msg(events, EVT_ERROR, "Cannot decode tile, memory error\n");
    return 0;
}

/* Then its packets, as far as `limits` lets it; `out` then says how much there
 * is of it. 0: an error. */
int dfv_opj_read_tile(opj_codec_t *codec, dfv_opj_limits *limits, dfv_opj_tile *out) {
    opj_j2k_t *j2k = j2k_of(codec);
    opj_event_mgr_t *events = &((opj_codec_private_t *)codec)->m_event_mgr;
    const OPJ_UINT32 index = out->index;
    opj_tcd_t *tcd = j2k->m_tcd;
    opj_tcp_t *tcp = &j2k->m_cp.tcps[index];
    OPJ_UINT32 read = 0;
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
    dfv_t2 t2 = {{tcd->image, tcd->cp}, limits};
    if (!opj_t2_decode_packets(tcd, &t2.t2, index, tcd->tcd_image->tiles, tcp->m_data, &read, tcp->m_data_size,
                               j2k->cstr_index, events)) return 0;
    walk(j2k, out, NULL);
    return 1;
}

/* Writes down the tile that dfv_opj_read_tile told of, whose counts must be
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
