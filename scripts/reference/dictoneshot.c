/* One-shot or streaming compression with a dictionary, through `ZSTD_CCtx_loadDictionary`.
 *
 * WHY THIS EXISTS. `oneshot.c` has no dictionary argument, so the `-D` path had no oracle of the
 * shape the encoder actually has. The CLI is not a substitute: it streams and chooses its own
 * chunk boundaries, and for a dictionary it goes through `ZSTD_initLocalDict`/CDict. This harness
 * exercises the same public entry point with either a raw-content file or a formatted one
 * (`ZSTD_dct_auto`), and can feed the source in caller-chosen pieces so the streaming path is
 * compared with `cmp` too.
 *
 * usage: dictoneshot <level> <in> <out> <dict> [stream:<chunk>]
 *
 * The checksum is on, as in `oneshot.c`. Without `stream:` the whole source is one
 * `ZSTD_compress2` call with its size pledged. With `stream:<chunk>`, pieces of that many bytes
 * are passed with `ZSTD_e_continue` and the frame is closed by an empty `ZSTD_e_end`; no size is
 * pledged, because a stream does not know it.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

static void fail(const char *what, size_t code) {
    fprintf(stderr, "%s: %s\n", what, ZSTD_getErrorName(code));
    exit(1);
}

static void *read_file(const char *path, size_t *size) {
    FILE *f = fopen(path, "rb");
    if (!f) { perror(path); exit(1); }
    if (fseek(f, 0, SEEK_END) != 0) { perror(path); exit(1); }
    long n = ftell(f);
    if (n < 0) { perror(path); exit(1); }
    if (fseek(f, 0, SEEK_SET) != 0) { perror(path); exit(1); }
    void *data = malloc((size_t)n ? (size_t)n : 1);
    if (!data) { fclose(f); exit(1); }
    if (fread(data, 1, (size_t)n, f) != (size_t)n) { fclose(f); exit(1); }
    fclose(f);
    *size = (size_t)n;
    return data;
}

static void write_all(const char *path, const void *data, size_t size) {
    FILE *f = fopen(path, "wb");
    if (!f) { perror(path); exit(1); }
    if (fwrite(data, 1, size, f) != size) { fclose(f); exit(1); }
    fclose(f);
}

int main(int argc, char **argv) {
    if (argc < 5 || argc > 6) {
        fprintf(stderr, "usage: %s <level> <in> <out> <dict> [stream:<chunk>]\n", argv[0]);
        return 2;
    }
    int const level = atoi(argv[1]);
    size_t n = 0, dict_size = 0;
    void *src = read_file(argv[2], &n);
    void *dict = read_file(argv[4], &dict_size);

    size_t const cap = ZSTD_compressBound(n) + 4 * n + (128 * 1024);
    void *dst = malloc(cap ? cap : 1);
    if (!dst) return 1;

    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    if (!cctx) return 1;
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);
    /* `ZSTD_dct_auto`: a file with the magic is a full dictionary, anything else is raw content. */
    size_t r = ZSTD_CCtx_loadDictionary(cctx, dict, dict_size);
    if (ZSTD_isError(r)) fail("loadDictionary", r);

    size_t out_size;
    if (argc == 6 && strncmp(argv[5], "stream:", 7) == 0) {
        size_t const chunk = (size_t)strtoull(argv[5] + 7, NULL, 10);
        if (chunk == 0) { fprintf(stderr, "chunk must be positive\n"); return 2; }
        ZSTD_outBuffer out = { dst, cap, 0 };
        size_t pos = 0;
        while (pos < n) {
            size_t const take = (n - pos < chunk) ? n - pos : chunk;
            ZSTD_inBuffer in = { (const char *)src + pos, take, 0 };
            for (;;) {
                r = ZSTD_compressStream2(cctx, &out, &in, ZSTD_e_continue);
                if (ZSTD_isError(r)) fail("compressStream2(continue)", r);
                if (in.pos == in.size) break;
            }
            pos += take;
        }
        ZSTD_inBuffer in = { NULL, 0, 0 };
        for (;;) {
            r = ZSTD_compressStream2(cctx, &out, &in, ZSTD_e_end);
            if (ZSTD_isError(r)) fail("compressStream2(end)", r);
            if (r == 0) break;
        }
        out_size = out.pos;
    } else {
        r = ZSTD_compress2(cctx, dst, cap, src, n);
        if (ZSTD_isError(r)) fail("compress2", r);
        out_size = r;
    }

    write_all(argv[3], dst, out_size);
    printf("%zu\n", out_size);
    ZSTD_freeCCtx(cctx);
    free(src); free(dict); free(dst);
    return 0;
}
