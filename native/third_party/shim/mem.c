/* See mem.h. */
#include "mem.h"

#include <stdatomic.h>

#undef malloc
#undef calloc
#undef realloc
#undef free

/* Whether so many more bytes may be taken; NULL: always. */
static bool (*volatile ask)(size_t);

void DFV_NAME(DFV_LIB, set_room)(bool (*room)(size_t)) { ask = room; }

/* Smaller things are not asked about. */
#ifndef DFV_ASK_FROM
#define DFV_ASK_FROM 4096
#endif

static bool has_room(size_t size) {
    bool (*const room)(size_t) = ask;
    return size < DFV_ASK_FROM || !room || room(size);
}

/* How often there was none: a library may only say that something went wrong. */
static atomic_uint short_of;

unsigned DFV_NAME(DFV_LIB, short_of)(void) { return atomic_load(&short_of); }

static void *given(void *p) {
    if (!p) atomic_fetch_add(&short_of, 1);
    return p;
}

void *dfv_malloc(size_t size) { return given(has_room(size) ? malloc(size) : NULL); }

void *dfv_calloc(size_t count, size_t size) {
    if (size && count > (size_t) -1 / size) return given(NULL);
    return given(has_room(count * size) ? calloc(count, size) : NULL);
}

void *dfv_realloc(void *p, size_t size) { return given(has_room(size) ? realloc(p, size) : NULL); }

/* Whether someone else lets go of it, later; NULL: nobody. Of pieces of a
 * megabyte or more, which the system takes back page by page. */
static bool (*volatile keeper)(void *);
#if defined(_WIN32)
#include <malloc.h>
#define SIZE_OF _msize
#elif defined(__APPLE__)
#include <malloc/malloc.h>
#define SIZE_OF malloc_size
#else
#include <malloc.h>
#define SIZE_OF malloc_usable_size
#endif

void DFV_NAME(DFV_LIB, set_keeper)(bool (*keeps)(void *)) { keeper = keeps; }

void DFV_NAME(DFV_LIB, let_go)(void *p) { free(p); }

void dfv_free(void *p) {
    bool (*const keeps)(void *) = keeper;
    if (!p || !keeps || SIZE_OF(p) < 1 << 20 || !keeps(p)) free(p);
}
