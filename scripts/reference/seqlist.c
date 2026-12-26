/* Every sequence on its own line, as `litLength offset matchLength`, so a port's
 * stream can be diffed against the reference's line by line. */
#define ZSTD_STATIC_LINKING_ONLY
#include <stdio.h>
#include <stdlib.h>
#include "zstd.h"

int main(int argc, char **argv) {
    if (argc < 4) { fprintf(stderr, "usage: %s <file> <level> <maxBytes>\n", argv[0]); return 2; }
    int level = atoi(argv[2]);
    size_t limit = (size_t)atoll(argv[3]);
    FILE *f = fopen(argv[1], "rb");
    if (!f) { perror("open"); return 1; }
    fseek(f, 0, SEEK_END); long size = ftell(f); fseek(f, 0, SEEK_SET);
    size_t take = (size_t)size < limit ? (size_t)size : limit;
    void *src = malloc(take);
    if (fread(src, 1, take, f) != take) { perror("read"); return 1; }
    fclose(f);

    size_t cap = take / 3 + 1024;
    ZSTD_Sequence *seqs = malloc(cap * sizeof(*seqs));
    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    size_t n = ZSTD_generateSequences(cctx, seqs, cap, src, take);
    if (ZSTD_isError(n)) { fprintf(stderr, "generate: %s\n", ZSTD_getErrorName(n)); return 1; }
    for (size_t i = 0; i < n; i++)
        printf("%u %u %u %u\n", seqs[i].litLength, seqs[i].offset, seqs[i].matchLength, seqs[i].rep);
    free(seqs); free(src); ZSTD_freeCCtx(cctx);
    return 0;
}
