/* dfv_kernels.dll: the one inner loop of Deep Field Viewer that numpy can't
 * do quickly. Built by native\build.ps1; imaging.py falls back to numpy when
 * the DLL is missing. Plain C, called through ctypes (which releases the GIL,
 * so many bands are halved at once).
 */
#include <stddef.h>
#include <stdint.h>
#include <emmintrin.h> /* SSE2: part of every x64 CPU */

/* Half-size copy of an 8-bit RGB image: each output pixel is the rounded mean
 * of a 2x2 block, (a + b + c + d + 2) >> 2. src must hold 2*out_h rows of
 * 2*out_w pixels. */
__declspec(dllexport) void dfv_half_rgb8(const uint8_t *src, ptrdiff_t src_stride,
                                         uint8_t *dst, ptrdiff_t dst_stride,
                                         int out_w, int out_h)
{
    const __m128i zero = _mm_setzero_si128();
    const __m128i two = _mm_set1_epi16(2);
    for (int y = 0; y < out_h; y++) {
        const uint8_t *a = src + (ptrdiff_t)(2 * y) * src_stride;
        const uint8_t *b = a + src_stride;
        uint8_t *d = dst + (ptrdiff_t)y * dst_stride;
        int x = 0;
        /* Two output pixels at a time: 12 source bytes per row. Add the rows
         * as 16-bit lanes, then add each pixel to its right-hand neighbour
         * (3 lanes along). Reads 16 bytes, so stop early enough to stay inside
         * the row. */
        for (; x + 2 <= out_w - 2; x += 2) {
            __m128i ra = _mm_loadu_si128((const __m128i *)a);
            __m128i rb = _mm_loadu_si128((const __m128i *)b);
            __m128i lo = _mm_add_epi16(_mm_unpacklo_epi8(ra, zero), _mm_unpacklo_epi8(rb, zero)); /* bytes 0..7  */
            __m128i hi = _mm_add_epi16(_mm_unpackhi_epi8(ra, zero), _mm_unpackhi_epi8(rb, zero)); /* bytes 8..15 */
            /* pixel 0 = bytes 0..2 + 3..5 ; pixel 1 = bytes 6..8 + 9..11 */
            __m128i p0 = _mm_add_epi16(lo, _mm_srli_si128(lo, 6));          /* lanes 0..2 valid */
            __m128i mid = _mm_or_si128(_mm_srli_si128(lo, 12), _mm_slli_si128(hi, 4)); /* bytes 6..13 */
            __m128i p1 = _mm_add_epi16(mid, _mm_srli_si128(mid, 6));        /* lanes 0..2 valid */
            p0 = _mm_srli_epi16(_mm_add_epi16(p0, two), 2);
            p1 = _mm_srli_epi16(_mm_add_epi16(p1, two), 2);
            /* lanes 0..2 of p0 then lanes 0..2 of p1 -> 6 bytes */
            __m128i both = _mm_or_si128(_mm_and_si128(p0, _mm_set_epi16(0, 0, 0, 0, 0, -1, -1, -1)),
                                        _mm_slli_si128(_mm_and_si128(p1, _mm_set_epi16(0, 0, 0, 0, 0, -1, -1, -1)), 6));
            __m128i out = _mm_packus_epi16(both, zero);
            uint8_t tmp[16];
            _mm_storeu_si128((__m128i *)tmp, out);
            d[0] = tmp[0]; d[1] = tmp[1]; d[2] = tmp[2];
            d[3] = tmp[3]; d[4] = tmp[4]; d[5] = tmp[5];
            a += 12; b += 12; d += 6;
        }
        for (; x < out_w; x++) {
            d[0] = (uint8_t)((a[0] + a[3] + b[0] + b[3] + 2) >> 2);
            d[1] = (uint8_t)((a[1] + a[4] + b[1] + b[4] + 2) >> 2);
            d[2] = (uint8_t)((a[2] + a[5] + b[2] + b[5] + 2) >> 2);
            a += 6; b += 6; d += 3;
        }
    }
}

/* Same thing without SIMD, kept for testing the fast path against. */
__declspec(dllexport) void dfv_half_rgb8_plain(const uint8_t *src, ptrdiff_t src_stride,
                                               uint8_t *dst, ptrdiff_t dst_stride,
                                               int out_w, int out_h)
{
    for (int y = 0; y < out_h; y++) {
        const uint8_t *a = src + (ptrdiff_t)(2 * y) * src_stride;
        const uint8_t *b = a + src_stride;
        uint8_t *d = dst + (ptrdiff_t)y * dst_stride;
        for (int x = 0; x < out_w; x++) {
            d[0] = (uint8_t)((a[0] + a[3] + b[0] + b[3] + 2) >> 2);
            d[1] = (uint8_t)((a[1] + a[4] + b[1] + b[4] + 2) >> 2);
            d[2] = (uint8_t)((a[2] + a[5] + b[2] + b[5] + 2) >> 2);
            a += 6; b += 6; d += 3;
        }
    }
}
