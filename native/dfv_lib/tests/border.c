/* border THREADS ROUNDS PICTURE...: every function of deepfield.h as a program in C has it.
 * Each picture's answers, from its path and from its bytes, are the same on THREADS threads
 * at once as they were on one, and on a thread with little stack. Run by check.py. */
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <windows.h>
#else
#include <sys/wait.h>
#include <unistd.h>
#endif
#include "deepfield.h"

#define ASKED 5
static const char *const OPTIONS[ASKED] = {
    "", "width=64&height=64&format=png", "width=50&height=40", "format=png&width=90&threads=2", "format=webp&width=90&memory_mb=600",
};

typedef struct { const char *path; char name[64]; void *data; size_t size; uint64_t want[ASKED]; } picture;
static picture *pictures;
static int count, rounds, wrong, opened;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static void fail(const char *what, const char *of) {
    pthread_mutex_lock(&lock);
    printf("WRONG: %s: %s\n", of, what);
    fflush(stdout);
    wrong++;
    pthread_mutex_unlock(&lock);
}

static void expect(int yes, const char *what) {
    if (!yes) fail(what, "expected");
}

static uint64_t sum(uint64_t h, const void *data, size_t size) {
    const unsigned char *p = data;
    size_t i;
    for (i = 0; i < size; i++) h = (h ^ p[i]) * 1099511628211u;
    return h;
}

/* What the call gives, as one number: its status, and all that is in the output. */
static uint64_t asked(int which, const dfe_input *in, const char *name, int *status) {
    char options[160];
    dfe_output *out = NULL;
    uint64_t h = 14695981039346656037u;
    int size[3];
    snprintf(options, sizeof options, "%s%sname=%s", OPTIONS[which], OPTIONS[which][0] ? "&" : "", name);
    size[0] = which == 0 ? dfe_info(in, options, &out)
            : which == 1 ? dfe_thumbnail(in, options, NULL, &out)
            : which == 2 ? dfe_pixels(in, options, NULL, &out)
                         : dfe_convert(in, options, NULL, &out);
    if (out == NULL) {
        fail("no output", name);
        return 0;
    }
    size[1] = dfe_width(out);
    size[2] = dfe_height(out);
    if (size[0] == 0 && which == 2 && dfe_size(out) != (size_t)size[1] * size[2] * 4) fail("the size of its pixels", name);
    if (size[0] == 0 && dfe_size(out) == 0) fail("nothing in the output", name);
    if (size[0] != 0 && dfe_message(out)[0] == 0) fail("no words for what went wrong", name);
    if (size[0] == 500 || size[0] == 501) fail(dfe_message(out), name);
    *status = size[0];
    h = sum(h, size, sizeof size);
    h = sum(h, dfe_data(out), dfe_size(out));
    h = sum(h, dfe_type(out), strlen(dfe_type(out)));
    dfe_free(out);
    return h;
}

static uint64_t of(const picture *p, int which, int from_bytes, int *status) {
    dfe_input in = {0};
    if (from_bytes) {
        in.data = p->data;
        in.size = p->size;
    } else {
        in.path = p->path;
    }
    return asked(which, &in, p->name, status);
}

static void *at_once(void *arg) {
    size_t i, n = (size_t)count * ASKED * 2, from = (size_t)arg * 7;
    int r, status;
    for (r = 0; r < rounds; r++) {
        for (i = 0; i < n; i++) {
            size_t k = (i + from) % n;
            const picture *p = &pictures[k / (ASKED * 2)];
            int which = (int)(k / 2 % ASKED);
            if (of(p, which, (int)(k % 2), &status) != p->want[which]) fail("another answer on many threads", p->name);
        }
    }
    return NULL;
}

/* The same once more from a thread with as little stack as web servers and others give theirs. */
#define LITTLE (256 << 10)
#ifdef _WIN32
static DWORD WINAPI once(void *arg) {
    at_once(arg);
    return 0;
}

static void little_stack(void) {
    /* (pthread's own way would set what is there at first, not the most there can be.) */
    HANDLE thread = CreateThread(NULL, LITTLE, once, NULL, STACK_SIZE_PARAM_IS_A_RESERVATION, NULL);
    expect(thread != NULL, "a thread with little stack");
    WaitForSingleObject(thread, INFINITE);
    CloseHandle(thread);
}
#else
static void little_stack(void) {
    pthread_attr_t little;
    pthread_t thread;
    pthread_attr_init(&little);
    if (pthread_attr_setstacksize(&little, LITTLE) != 0 || pthread_create(&thread, &little, at_once, NULL) != 0) fail("no thread", "little stack");
    else pthread_join(thread, NULL);
    pthread_attr_destroy(&little);
}
#endif

static int said(int status, dfe_output **out) {
    expect(*out != NULL && (status == 0) == (dfe_size(*out) > 0), "an output that fits the status");
    dfe_free(*out);
    *out = NULL;
    return status;
}

/* How many components a JPEG's header names: 1, 3 or 4 (CMYK); 0: it has none. */
static int components(const unsigned char *data, size_t size) {
    size_t at = 2;
    while (at + 10 <= size && data[at] == 0xFF) {
        int marker = data[at + 1];
        if (marker == 0xFF) {
            at++; /* (a fill byte) */
            continue;
        }
        if (marker >= 0xC0 && marker <= 0xCF && marker != 0xC4 && marker != 0xC8 && marker != 0xCC) return data[at + 9];
        at += 2 + ((size_t)data[at + 2] << 8 | data[at + 3]);
    }
    return 0;
}

/* What is missing of a damaged picture is said of its pixels, too.
 *
 * Of grey and colour JPEGs that are cut in half the upper part is there. Half of a CMYK one may be
 * refused as damaged (so it is for the command line): of a small one it can be all profile and no
 * picture, and not each of their readers gives a part. What has to hold is that both calls say so
 * alike. (Not for arithmetic coding, whose reader gives all or nothing, nor for a few pixels.) */
static void half_a_jpeg(void) {
    int i;
    for (i = 0; i < count; i++) {
        const char *end = strrchr(pictures[i].name, '.');
        dfe_input half = {0};
        dfe_output *file = NULL, *pixels = NULL;
        if (end == NULL || strcmp(end, ".jpg") != 0) continue;
        half.data = pictures[i].data;
        half.size = pictures[i].size / 2;
        {
            int one = dfe_thumbnail(&half, "width=100", NULL, &file), other = dfe_pixels(&half, "width=100", NULL, &pixels);
            int cmyk = components(pictures[i].data, pictures[i].size) == 4;
            expect(one == other && (one == 0 || (cmyk && one == 422)), cmyk ? "half a CMYK JPEG" : "half a JPEG");
        }
        expect(dfe_message(file)[0] != 0 && strcmp(dfe_message(file), dfe_message(pixels)) == 0, "words about half a JPEG");
        dfe_free(file);
        dfe_free(pixels);
    }
}

static void arguments(void) {
    dfe_output *out = NULL;
    dfe_input none = {0}, both = {0}, gone = {0}, text = {0}, good = {0};
    dfe_stop *stop = dfe_stop_new();
    expect(dfe_version() == 10000, "the version");
    expect(dfe_formats(NULL) == 400, "no place for the output");
    expect(said(dfe_formats(&out), &out) == 0, "the formats");
    expect(said(dfe_info(NULL, NULL, &out), &out) == 400, "no input");
    expect(said(dfe_info(&none, NULL, &out), &out) == 400, "an empty input");
    good.path = both.path = pictures[0].path;
    both.data = "x";
    both.size = 1;
    expect(said(dfe_info(&both, NULL, &out), &out) == 400, "two inputs");
    gone.path = "no/such/file.png";
    expect(said(dfe_info(&gone, NULL, &out), &out) >= 400, "a file that isn't there");
    gone.path = "\xff\xfe.png";
    expect(said(dfe_info(&gone, NULL, &out), &out) == 400, "a path that isn't UTF-8");
    text.data = "only words";
    text.size = 10;
    expect(said(dfe_info(&text, NULL, &out), &out) == 415, "no picture");
    text.size = 0;
    expect(said(dfe_info(&text, NULL, &out), &out) >= 415, "no bytes");
    expect(said(dfe_thumbnail(&good, NULL, NULL, &out), &out) == 400, "no size for a thumbnail");
    expect(said(dfe_thumbnail(&good, "width=20&wide=3", NULL, &out), &out) == 400, "an option there isn't");
    expect(said(dfe_thumbnail(&good, "width=20&threads=0", NULL, &out), &out) == 400, "no threads");
    expect(said(dfe_pixels(&good, "width=20&format=png", NULL, &out), &out) == 400, "pixels in a format");
    expect(said(dfe_convert(&good, "width=20", NULL, &out), &out) == 400, "no format to convert to");
    expect(said(dfe_convert(&good, "format=png&page=9999", NULL, &out), &out) == 422, "a page there isn't");
    expect(said(dfe_thumbnail(&good, "width=20", stop, &out), &out) == 0, "not stopped yet");
    dfe_stop_now(stop);
    expect(said(dfe_thumbnail(&good, "width=20", stop, &out), &out) == 504, "stopped");
    dfe_stop_free(stop);
    dfe_stop_free(NULL);
    dfe_stop_now(NULL);
    dfe_free(NULL);
    expect(dfe_size(NULL) == 0 && dfe_data(NULL) == NULL && dfe_message(NULL)[0] == 0, "nothing of nothing");
}

#ifndef _WIN32
/* A child of fork() is told that it can't, and doesn't wait for ever. (It answers through a
 * pipe: how it ends is valgrind's business.) */
static void forked(void) {
    int ends[2], answer = 0;
    pid_t child;
    if (pipe(ends) != 0) {
        fail("no pipe", "fork()");
        return;
    }
    child = fork();
    if (child == 0) {
        dfe_input in = {0};
        dfe_output *out = NULL;
        alarm(20);
        in.path = pictures[0].path;
        answer = dfe_thumbnail(&in, "width=20", NULL, &out);
        if (dfe_message(out)[0] == 0 || write(ends[1], &answer, sizeof answer) < 0) answer = 0;
        _exit(0);
    }
    close(ends[1]);
    expect(child > 0 && read(ends[0], &answer, sizeof answer) == sizeof answer && answer == 501, "a child of fork() is refused");
    close(ends[0]);
    waitpid(child, NULL, 0);
}
#endif

int main(int argc, char **argv) {
    int i, k, status = 0, threads = argc > 3 ? atoi(argv[1]) : 0;
    pthread_t *ids;
    if (threads < 1) {
        fprintf(stderr, "border THREADS ROUNDS PICTURE...\n");
        return 2;
    }
    rounds = atoi(argv[2]);
    count = argc - 3;
    pictures = calloc((size_t)count, sizeof *pictures);
    ids = calloc((size_t)threads, sizeof *ids);
    for (i = 0; i < count; i++) {
        picture *p = &pictures[i];
        const char *dot = strrchr(argv[i + 3], '.');
        FILE *f = fopen(argv[i + 3], "rb");
        if (f == NULL) {
            perror(argv[i + 3]);
            return 2;
        }
        p->path = argv[i + 3];
        snprintf(p->name, sizeof p->name, "picture%d%s", i, dot != NULL ? dot : "");
        fseek(f, 0, SEEK_END);
        p->size = (size_t)ftell(f);
        rewind(f);
        p->data = malloc(p->size + 1);
        if (fread(p->data, 1, p->size, f) != p->size) return 2;
        fclose(f);
        for (k = 0; k < ASKED; k++) {
            p->want[k] = of(p, k, 0, &status);
            opened += status == 0;
            if (of(p, k, 1, &status) != p->want[k]) fail(k == 0 ? "info: another answer from its bytes" : "another answer from its bytes", p->path);
        }
    }
    arguments();
    half_a_jpeg();
    little_stack();
    for (i = 0; i < threads; i++) pthread_create(&ids[i], NULL, at_once, (void *)(size_t)i);
    for (i = 0; i < threads; i++) pthread_join(ids[i], NULL);
#ifndef _WIN32
    forked();
#endif
    for (i = 0; i < count; i++) free(pictures[i].data);
    free(pictures);
    free(ids);
    printf("%d pictures, %d of %d answers good, %d threads, %d rounds: %d wrong\n", count, opened, count * ASKED, threads, rounds, wrong);
    return wrong != 0;
}
