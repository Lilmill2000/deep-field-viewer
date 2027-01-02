/* thumbnail PICTURE OUT [OPTIONS]: a small picture of another, such as
 *     thumbnail photo.cr2 small.jpg "width=256&height=256&fit=cover"
 *
 * Linux:   cc thumbnail.c -ldeepfield -o thumbnail
 * Windows: gcc thumbnail.c deepfield.dll -o thumbnail.exe
 */
#include <stdio.h>
#include "deepfield.h"

int main(int argc, char **argv) {
    dfe_input in = {0};
    dfe_output *out = NULL;
    const char *options = argc > 3 ? argv[3] : "width=256&height=256";
    FILE *file;
    int status, written;

    if (argc < 3) {
        fprintf(stderr, "thumbnail PICTURE OUT [OPTIONS]\n");
        return 2;
    }
    in.path = argv[1];  /* (UTF-8: on Windows take it from wmain and convert it.) */
    status = dfe_thumbnail(&in, options, NULL, &out);
    if (status != 0) {
        fprintf(stderr, "%d: %s\n", status, dfe_message(out));
        dfe_free(out);
        return 1;
    }
    printf("%d x %d, %s, %lu bytes\n", dfe_width(out), dfe_height(out), dfe_type(out), (unsigned long)dfe_size(out));
    if (dfe_message(out)[0] != 0) {
        printf("%s\n", dfe_message(out));
    }
    file = fopen(argv[2], "wb");
    written = file != NULL && fwrite(dfe_data(out), 1, dfe_size(out), file) == dfe_size(out);
    if (file != NULL && fclose(file) != 0) {
        written = 0;
    }
    dfe_free(out);
    if (!written) {
        perror(argv[2]);
        return 1;
    }
    return 0;
}
