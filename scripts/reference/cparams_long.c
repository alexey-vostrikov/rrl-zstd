/* What the reference decides for a level once `--long` pins the window.
 *
 * `cparams_dump` prints the row for a size, without `--long`, so it cannot answer this: the
 * clamp in `ZSTD_adjustCParams_internal` runs after the row is chosen and after `--long`
 * overrides `windowLog`, and it is what sets `hashLog`, `chainLog` and therefore the tree's ring
 * mask. Prints the applied parameters, not the requested ones. */
#define ZSTD_STATIC_LINKING_ONLY
#include <stdio.h>
#include <stdlib.h>
#include "zstd.h"

int main(int argc, char **argv) {
    if (argc < 3) { fprintf(stderr, "usage: %s <level> <windowLog>\n", argv[0]); return 2; }
    int level = atoi(argv[1]);
    int wlog = atoi(argv[2]);
    ZSTD_CCtx *c = ZSTD_createCCtx();
    ZSTD_CCtx_setParameter(c, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(c, ZSTD_c_windowLog, wlog);
    ZSTD_CCtx_setParameter(c, ZSTD_c_enableLongDistanceMatching, 1);
    /* Enough input for the level's own row to be the one under test: the size that picks the row
     * has to be past every small-input adjustment, so ask for a large frame. */
    ZSTD_CCtx_setPledgedSrcSize(c, 1 << 24);
    /* The row is only applied during a compression, so run one. Pledged size keeps the row the
     * one a 16 MiB frame would use while the buffer itself stays small. */
    size_t const n = 64 * 1024;
    void *src = calloc(1, n);
    size_t const cap = ZSTD_compressBound(n);
    void *dst = malloc(cap);
    size_t const csize = ZSTD_compress2(c, dst, cap, src, n);
    if (ZSTD_isError(csize)) { fprintf(stderr, "compress: %s\n", ZSTD_getErrorName(csize)); return 1; }
    int strat = -1, w = -1, h = -1, ch = -1, sl = -1, mm = -1, tl = -1;
    ZSTD_CCtx_getParameter(c, ZSTD_c_strategy, &strat);
    ZSTD_CCtx_getParameter(c, ZSTD_c_windowLog, &w);
    ZSTD_CCtx_getParameter(c, ZSTD_c_hashLog, &h);
    ZSTD_CCtx_getParameter(c, ZSTD_c_chainLog, &ch);
    ZSTD_CCtx_getParameter(c, ZSTD_c_searchLog, &sl);
    ZSTD_CCtx_getParameter(c, ZSTD_c_minMatch, &mm);
    ZSTD_CCtx_getParameter(c, ZSTD_c_targetLength, &tl);
    printf("level %d windowLog %d -> W=%d C=%d H=%d S=%d L=%d TL=%d strategy=%d\n",
           level, wlog, w, ch, h, sl, mm, tl, strat);
    ZSTD_freeCCtx(c);
    return 0;
}
