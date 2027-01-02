/* Deep Field Viewer's engine as a library, version 1.0.0. Licence: MIT.
 *
 * NO SANDBOX: a picture is read inside your program, and a fault in one of the libraries
 * that read it ends your program. For strangers' files use dfv-server.
 *
 * - Any thread may call, with little stack too, and calls may overlap. They share the memory
 *   and the cores: a large picture waits until there is room for it beside the others. The
 *   work is done on threads of the library's own, also the opening of the file: what you have
 *   set for your thread alone (a user you stand in for on Windows, say) isn't theirs.
 * - The library can't be unloaded again: its threads stay.
 * - It mustn't be used in a child made by fork() after the parent's first call, as the
 *   threads aren't there. Each call then gives 501. (Python's multiprocessing with "fork",
 *   web servers that fork after they have loaded their modules.) exec() is no matter.
 * - On Linux and macOS it sets a handler for SIGBUS at the first call, which passes on what
 *   isn't its own; a handler of yours that is set later takes its place. On Windows it has
 *   a vectored exception handler.
 * - A call makes a folder "deepfield-..." where the system keeps temporary files (TMPDIR,
 *   TEMP) for what it makes, readable by this user only, and takes it away again. If your
 *   program ends during the call it stays, on Windows and macOS with the whole picture in it
 *   if that came as data. A later program's first call deletes what is older than a day.
 */
#ifndef DEEPFIELD_H
#define DEEPFIELD_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* A file by its path (UTF-8), or what is in one: `data` and its `size`, which must stay as
 * they are until the call is over. The other is NULL. */
typedef struct { const char *path; const void *data; size_t size; } dfe_input;
typedef struct dfe_output dfe_output;
typedef struct dfe_stop dfe_stop;

/* 10000 is 1.0.0. */
int dfe_version(void);

/* Each gives 0, or the status that dfv-server would answer with:
 *   400 an option or an argument is wrong     501 not available here
 *   415 no kind of picture that is known      504 stopped (dfe_stop_now)
 *   422 damaged, or there is no such page     507 not enough memory or disk
 *   500 a fault in the library
 * *out is set either way, unless memory is out, and is yours to free; dfe_message says in
 * words what went wrong.
 *
 * options: as in the address of a request to dfv-server, values percent-encoded:
 * "width=256&height=256&fit=cover". NULL: none. What there is, is in docs/SERVER.md. Only
 * here there are also
 *   threads=N     at most so many threads for this picture
 *   memory_mb=N   at most about so much memory for it. What needs more goes through the
 *                 disk, or loses its transparency or the bits beyond 8 (dfe_message says
 *                 so), or gives 507
 * With `data`, or a path that doesn't end in the kind, a file is known by its contents, camera
 * RAW files too. A few kinds have nothing to be known by (WBMP, IM, old PICT files, a rare RAW
 * file): "name=photo.wbmp" tells them, and dfe_message asks for it where it is missed.
 *
 * stop: NULL, or what another thread can stop the call with. */

/* What can be read and written, as JSON. */
int dfe_formats(dfe_output **out);
/* What a picture is, as JSON. */
int dfe_info(const dfe_input *in, const char *options, dfe_output **out);
/* A small picture as a file: upright, sRGB. Needs width or height. */
int dfe_thumbnail(const dfe_input *in, const char *options, dfe_stop *stop, dfe_output **out);
/* The same as pixels: 4 bytes each, red, green, blue and alpha (not multiplied in), the
 * rows from the top, each dfe_width() * 4 bytes long. Takes no format and no quality.
 * As with a file, dfe_message says what is missing of a damaged picture, and so on. */
int dfe_pixels(const dfe_input *in, const char *options, dfe_stop *stop, dfe_output **out);
/* A picture in another format. Needs format. */
int dfe_convert(const dfe_input *in, const char *options, dfe_stop *stop, dfe_output **out);

/* What is in an output, for as long as it isn't freed. */
const void *dfe_data(const dfe_output *out);
size_t dfe_size(const dfe_output *out);
int dfe_width(const dfe_output *out);            /* 0 if it is JSON */
int dfe_height(const dfe_output *out);
const char *dfe_type(const dfe_output *out);     /* the MIME type */
const char *dfe_message(const dfe_output *out);  /* what went wrong, or what was lost; "" */
void dfe_free(dfe_output *out);                  /* NULL is no matter, here and below */

/* One can stop several calls, and stays stopped. Free it when they are over. */
dfe_stop *dfe_stop_new(void);
void dfe_stop_now(dfe_stop *stop);
void dfe_stop_free(dfe_stop *stop);

#ifdef __cplusplus
}
#endif

#endif
