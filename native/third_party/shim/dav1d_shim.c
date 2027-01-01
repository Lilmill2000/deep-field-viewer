/* dav1d has no way to be stopped inside a picture. This is one, for another
 * thread than the one that waits for the picture (dfv_engine/src/avif/decode.rs):
 * what is decoded of it is given up as damaged data would be, after the 64 or
 * 128 rows of a tile that a thread is at. Told again until the decoder has
 * ended, as a picture that only begins forgets it; the decoder is to be closed
 * then. (2026-12-25, P6-F20b; dav1d 1.5.5, decoders with max_frame_delay = 1.) */
#ifdef __linux__
#define _GNU_SOURCE /* as dav1d's own build says: mem.h needs posix_memalign */
#endif
#include "config.h"

#include "src/internal.h"

void dfv_dav1d_stop(Dav1dContext *const c) {
    /* (With threads of its own `flush` would send them to sleep, and nobody
     * would end the picture.) */
    if (c->n_tc == 1)
        atomic_store(c->flush, 1);
    else
        atomic_store(&c->fc[0].task_thread.error, 1);
}
