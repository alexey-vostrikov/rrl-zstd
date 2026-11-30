/*
 * Dump `ZSTD_getCParams(level, srcSize, 0)` for every level this crate tabulates over the source
 * sizes the parameter table is transcribed from. The output is `docs/cparams-1.4.8.tsv`, and the
 * test `every_numeric_row_matches_the_reference_dump` reads that file as its oracle.
 *
 * This is not a test of the reference: it is the reference answering, so that the table in
 * `ruzstd/src/encoding/parameters.rs` can be checked against numbers instead of eyeballed.
 *
 * Build against a zstd 1.4.8 tree (the archive must be built first, `make -C lib libzstd.a`):
 *
 *   gcc -O2 -Ilib scripts/cparams_dump.c lib/libzstd.a -pthread -o cparams_dump
 *   ./cparams_dump > docs/cparams-1.4.8.tsv
 *
 * The comment header at the top of the committed TSV is added by hand after the redirect;
 * keeping the dump itself free of prose means a diff of the file shows only numbers.
 *
 * Levels -10..22. The reference answers differently in three regions, and all three are here:
 *
 *   * negative - row 0 of the table (the "base for negative levels" row) with
 *     `targetLength = -level`, which the fast loop reads as its step;
 *   * 0        - row 0 unchanged;
 *   * 1..22    - the level's own row.
 *
 * The sizes cover all four rows of `ZSTD_defaultCParameters` and both sides of every boundary:
 * 1024 and 16384 (<= 16 KB), 100000 and 131072 (<= 128 KB), 200000 and 262144 (<= 256 KB, the
 * boundary is inclusive), 300000, 8 600 000 and 20 600 000 (larger).
 */
#include <stdio.h>

#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

static const char *sname(ZSTD_strategy s)
{
    switch (s) {
    case ZSTD_fast: return "fast";
    case ZSTD_dfast: return "dfast";
    case ZSTD_greedy: return "greedy";
    case ZSTD_lazy: return "lazy";
    case ZSTD_lazy2: return "lazy2";
    case ZSTD_btlazy2: return "btlazy2";
    case ZSTD_btopt: return "btopt";
    case ZSTD_btultra: return "btultra";
    case ZSTD_btultra2: return "btultra2";
    default: return "?";
    }
}

int main(void)
{
    unsigned long long sizes[] = {1024ULL, 16384ULL, 100000ULL, 131072ULL,
                                  200000ULL, 262144ULL, 300000ULL, 8600000ULL, 20600000ULL};
    printf("size\tlevel\tW\tC\tH\tS\tL\tTL\tstrategy\n");
    for (unsigned i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
        for (int level = -10; level <= 22; level++) {
            ZSTD_compressionParameters p = ZSTD_getCParams(level, sizes[i], 0);
            printf("%llu\t%d\t%u\t%u\t%u\t%u\t%u\t%u\t%s\n",
                   sizes[i], level, p.windowLog, p.chainLog, p.hashLog,
                   p.searchLog, p.minMatch, p.targetLength, sname(p.strategy));
        }
    }
    return 0;
}
