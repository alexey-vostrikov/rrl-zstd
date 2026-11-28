// Time the reference libzstd in-process: `cbench <matched|default> <level> <reps> <file>`.
// Prints `<mode>,<file>,<level>,<bytes>,<median_nanos>`. See docs/comparison.md.
//
// The image ships libzstd.so.1.4.8 without headers, so the four entry points are
// declared here and looked up with dlopen. That is deliberate: timing the CLI would
// measure process startup, which for a 400-byte file is most of the number.

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct ZSTD_CCtx_s ZSTD_CCtx;

// Parameter identifiers from zstd.h; they are part of the stable ABI.
#define ZSTD_c_compressionLevel 100
#define ZSTD_c_windowLog 101
#define ZSTD_c_contentSizeFlag 200
#define ZSTD_c_checksumFlag 201

static size_t (*p_createBound)(size_t);
static ZSTD_CCtx* (*p_createCCtx)(void);
static size_t (*p_freeCCtx)(ZSTD_CCtx*);
static size_t (*p_setParameter)(ZSTD_CCtx*, int, int);
static size_t (*p_compress2)(ZSTD_CCtx*, void*, size_t, const void*, size_t);

static double now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1e9 + (double)ts.tv_nsec;
}

static void* must_sym(void* h, const char* name) {
    void* s = dlsym(h, name);
    if (!s) {
        fprintf(stderr, "missing symbol %s\n", name);
        exit(2);
    }
    return s;
}

int main(int argc, char** argv) {
    if (argc < 5) {
        fprintf(stderr, "usage: cbench <matched|default> <level> <reps> <file>\n");
        return 2;
    }
    int matched = strcmp(argv[1], "matched") == 0;
    int level = atoi(argv[2]);
    int reps = atoi(argv[3]);
    const char* path = argv[4];

    void* h = dlopen("libzstd.so.1", RTLD_NOW);
    if (!h) {
        fprintf(stderr, "dlopen: %s\n", dlerror());
        return 2;
    }
    p_createBound = must_sym(h, "ZSTD_compressBound");
    p_createCCtx = must_sym(h, "ZSTD_createCCtx");
    p_freeCCtx = must_sym(h, "ZSTD_freeCCtx");
    p_setParameter = must_sym(h, "ZSTD_CCtx_setParameter");
    p_compress2 = must_sym(h, "ZSTD_compress2");

    FILE* f = fopen(path, "rb");
    if (!f) {
        perror(path);
        return 2;
    }
    fseek(f, 0, SEEK_END);
    long raw_len = ftell(f);
    fseek(f, 0, SEEK_SET);
    unsigned char* raw = malloc((size_t)raw_len);
    if (fread(raw, 1, (size_t)raw_len, f) != (size_t)raw_len) {
        fprintf(stderr, "short read\n");
        return 2;
    }
    fclose(f);

    size_t cap = p_createBound((size_t)raw_len);
    unsigned char* dst = malloc(cap);

    const char* name = strrchr(path, '/');
    name = name ? name + 1 : path;

    size_t size = 0;
    double* times = malloc(sizeof(double) * (size_t)reps);
    for (int rep = 0; rep <= reps; rep++) {
        ZSTD_CCtx* c = p_createCCtx();
        p_setParameter(c, ZSTD_c_compressionLevel, level);
        if (matched) {
            // Our own frame: no content size, no checksum, and the window the matcher
            // actually keeps (2 x 128 KiB).
            p_setParameter(c, ZSTD_c_windowLog, 18);
            p_setParameter(c, ZSTD_c_contentSizeFlag, 0);
            p_setParameter(c, ZSTD_c_checksumFlag, 0);
        }
        double t0 = now_ns();
        size_t written = p_compress2(c, dst, cap, raw, (size_t)raw_len);
        double dt = now_ns() - t0;
        p_freeCCtx(c);
        if (written > cap) {  // zstd reports errors as huge values
            fprintf(stderr, "compress error\n");
            return 2;
        }
        if (rep == 0) {
            if (written < 4 || dst[0] != 0x28 || dst[1] != 0xb5 || dst[2] != 0x2f || dst[3] != 0xfd) {
                fprintf(stderr, "not a zstd frame\n");
                return 2;
            }
            size = written;
        } else {
            if (written != size) {
                fprintf(stderr, "unstable size across reps\n");
                return 2;
            }
            times[rep - 1] = dt;
        }
    }
    // Median: a scheduler hiccup must not move the number.
    for (int i = 0; i < reps; i++)
        for (int j = i + 1; j < reps; j++)
            if (times[j] < times[i]) {
                double t = times[i];
                times[i] = times[j];
                times[j] = t;
            }
    printf("%s,%s,%d,%zu,%.0f\n", matched ? "c_matched" : "c_default", name, level, size, times[reps / 2]);
    free(times);
    free(dst);
    free(raw);
    dlclose(h);
    return 0;
}
