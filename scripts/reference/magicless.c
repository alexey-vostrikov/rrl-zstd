#define ZSTD_STATIC_LINKING_ONLY
/* One-shot compress of a whole file into a magicless zstd frame.
 *
 * WHY THIS EXISTS. The reference CLI has no `--format=zstd1-magicless`: `--help` lists
 * `--format=zstd|gzip|lz4|xz`, and `strings programs/zstd | grep -ci magicless` is 0. The
 * format is a library parameter, `ZSTD_c_format = ZSTD_f_zstd1_magicless`, so the only way to
 * produce a frame to test against is a C oracle. The frame is a normal one without its first
 * four bytes (`28 b5 2f fd`): it starts at the frame header descriptor.
 *
 * `ZSTD_c_format` and `ZSTD_f_zstd1_magicless` are not in the public API. They live behind
 * `ZSTD_STATIC_LINKING_ONLY`, which must be defined before `zstd.h` is included; without it the
 * build fails with three undeclared-identifier errors.
 *
 * The rest - one `ZSTD_compress2` call, checksum on - is the shape `oneshot.c` has, so the two
 * oracles differ by the format parameter and nothing else.
 *
 * usage: magicless <level> <in> <out>   (size printed to stdout)
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "zstd.h"

int main(int argc, char **argv) {
    if (argc < 4) { fprintf(stderr, "usage: %s <level> <in> <out>\n", argv[0]); return 2; }

    int level = atoi(argv[1]);
    FILE *f = fopen(argv[2], "rb");
    if (!f) { perror("in"); return 1; }
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    void *src = malloc((size_t)n);
    if (!src) { fclose(f); return 1; }
    if (fread(src, 1, (size_t)n, f) != (size_t)n) { fclose(f); return 1; }
    fclose(f);

    size_t cap = ZSTD_compressBound((size_t)n);
    void *dst = malloc(cap);
    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);
    size_t const set = ZSTD_CCtx_setParameter(cctx, ZSTD_c_format, ZSTD_f_zstd1_magicless);
    if (ZSTD_isError(set)) { fprintf(stderr, "format: %s\n", ZSTD_getErrorName(set)); return 1; }

    size_t r = ZSTD_compress2(cctx, dst, cap, src, (size_t)n);
    if (ZSTD_isError(r)) { fprintf(stderr, "compress: %s\n", ZSTD_getErrorName(r)); return 1; }

    FILE *o = fopen(argv[3], "wb");
    if (!o) { perror("out"); return 1; }
    if (fwrite(dst, 1, r, o) != r) { fclose(o); return 1; }
    fclose(o);

    printf("%zu\n", r);
    ZSTD_freeCCtx(cctx);
    free(src); free(dst);
    return 0;
}
