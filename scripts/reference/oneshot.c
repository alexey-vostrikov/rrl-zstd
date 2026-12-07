/* One-shot compress of a whole file: a single call with the size known, checksum on.
 *
 * WHY NOT THE CLI. `programs/zstd` streams, and it hands the library a source in chunks whose
 * boundaries are its own. `ZSTD_optimalBlockSize` sees a remainder smaller than 128 KB at the end
 * of such a chunk and returns `MIN(srcSize, blockSizeMax)`, so the reference ends blocks where the
 * CLI happened to refill rather than where the data said to. Measured on a 4 MB input at level 5:
 * the CLI writes 250 995 bytes, this call writes 250 956, and 250 956 is what our port writes.
 * A frame comparison against the CLI therefore reported a divergence of five-hundred-odd bytes on
 * inputs above ~1 MB that was purely a block-boundary artefact.
 *
 * This is the shape `FrameCompressor` has, which is what makes the two comparable at all.
 *
 * A fifth argument turns the long-distance matcher on, the way `--long=N` does in the CLI: the
 * window log is set and `ldmFlag` with it. `--long` also raises the level ceiling as `--ultra`
 * does, which matters only above level 19, so this does not repeat it.
 *
 * A fifth argument of the form `no-literals` turns literal compression off, the way
 * `--no-compress-literals` does; the window log argument is skipped then, since the two tests never
 * need both at once. Keeping this in the oracle rather than comparing against the CLI matters here
 * for the same reason it does above: the block splitter reads `savings`, so a different block
 * boundary changes which blocks it splits.
 *
 * usage: oneshot <level> <in> <out> [windowLog | no-literals]   (size printed to stdout)
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

int main(int argc, char **argv) {
    if (argc < 4) { fprintf(stderr, "usage: %s <level> <in> <out> [windowLog]\n", argv[0]); return 2; }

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
    ZSTD_inBuffer in = { src, (size_t)n, 0 };
    ZSTD_outBuffer out = { dst, cap, 0 };
    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);
    /* `hint=<N>` is `--size-hint=N`: parameters chosen for that size, while the frame still says
     * the size is unknown. That is `ZSTD_c_srcSizeHint` plus a streaming call, because
     * `ZSTD_compress2` pledges the size and a pledged size makes the hint irrelevant - the same
     * reason the CLI only applies it when the input is stdin. */
    int const hint_mode = argc > 4 && strncmp(argv[4], "hint=", 5) == 0;
    if (hint_mode) {
        ZSTD_CCtx_setParameter(cctx, ZSTD_c_srcSizeHint, atoi(argv[4] + 5));
        size_t r = ZSTD_compressStream2(cctx, &out, &in, ZSTD_e_end);
        if (ZSTD_isError(r)) { fprintf(stderr, "compress: %s\n", ZSTD_getErrorName(r)); return 1; }
        FILE *o = fopen(argv[3], "wb");
        if (!o) { perror("out"); return 1; }
        if (fwrite(out.dst, 1, out.pos, o) != out.pos) { fclose(o); return 1; }
        fclose(o);
        printf("%zu\n", out.pos);
        return 0;
    }
    if (argc > 4 && strcmp(argv[4], "no-literals") == 0) {
        ZSTD_CCtx_setParameter(cctx, ZSTD_c_literalCompressionMode, ZSTD_ps_disable);
    } else if (argc > 4) {
        int const windowLog = atoi(argv[4]);
        ZSTD_CCtx_setParameter(cctx, ZSTD_c_windowLog, windowLog);
        ZSTD_CCtx_setParameter(cctx, ZSTD_c_enableLongDistanceMatching, 1);
    }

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
