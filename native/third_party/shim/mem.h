/* Memory for a C library that asks first (dfv_engine/src/room.rs).
 *
 * Included ahead of every file of the library (`-include`, build_deps.py),
 * with DFV_LIB as its name: its malloc is dfv_<name>_malloc, and so on. mem.c,
 * built once for each library, has the functions themselves.
 *
 * Without memory a C library says so; Rust around it ends the program, for
 * the smallest thing. So the library is refused while there is some left,
 * as libjxl is (jxl_shim.cc). */
#ifndef DFV_MEM_H
#define DFV_MEM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

#define DFV_PASTE(lib, name) dfv_##lib##_##name
#define DFV_NAME(lib, name) DFV_PASTE(lib, name)
#define dfv_malloc DFV_NAME(DFV_LIB, malloc)
#define dfv_calloc DFV_NAME(DFV_LIB, calloc)
#define dfv_realloc DFV_NAME(DFV_LIB, realloc)
#define dfv_free DFV_NAME(DFV_LIB, free)

void *dfv_malloc(size_t size);
void *dfv_calloc(size_t count, size_t size);
void *dfv_realloc(void *p, size_t size);
void dfv_free(void *p);

#define malloc dfv_malloc
#define calloc dfv_calloc
#define realloc dfv_realloc
#define free dfv_free

#endif
