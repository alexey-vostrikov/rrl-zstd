/* Fixture generator for HUF_setMaxHeight.
 *
 * WHY THIS EXISTS
 *
 * `set_max_height` in `ruzstd/src/huff0/huff0_encoder.rs` is a port of the reference's
 * `HUF_setMaxHeight`, and 49 of its mutants survive the test suite. Round-trip tests cannot see
 * them: a tree with the wrong depth limit still produces a readable frame, only a different one,
 * and the fuzz corpus does not compare byte for byte against the reference. The invariant checks
 * that exist ("more bytes come out than went in") are satisfied by any tree that is merely valid.
 *
 * What distinguishes a right tree from a wrong one is the exact `nbBits` array. So this program
 * runs the reference's own tree builder on generated frequency distributions and writes down, for
 * each one, the counts, the depth limit and the resulting `nbBits` per symbol. The Rust test then
 * builds the same trees with our port and compares the arrays exactly.
 *
 * BUILD AND RUN (from the zstd 1.4.8 source tree, `tests/` so that the relative includes work):
 *
 *   cp $REPO/scripts/huff_fixgen.c tests/
 *   gcc -O1 -I lib -I lib/common -o huff_fixgen tests/huff_fixgen.c \
 *       lib/common/*.c lib/compress/huf_compress.c lib/compress/fse_compress.c lib/compress/hist.c
 *   ./huff_fixgen > $REPO/ruzstd/tests/fixtures/huff_setmaxheight.tsv
 *
 * `fse_compress.c` and `hist.c` are needed only because `HUF_buildCTable_wksp` reaches
 * `HUF_optimalTableLog` and the histogram helpers; building against `huf_compress.c` alone leaves
 * them undefined.
 *
 * The generator is deterministic: a fixed seed and an xorshift PRNG written out here, not the C
 * library's `rand()`, whose sequence differs between platforms.
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define HUF_STATIC_LINKING_ONLY
#include "huf.h"

/* xorshift64*, so the vector set is reproducible without depending on libc. */
static unsigned long long rng_state = 0x9E3779B97F4A7C15ULL;
static unsigned long long next_rand(void)
{
    unsigned long long x = rng_state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    rng_state = x;
    return x * 0x2545F4914F6CDD1DULL;
}

/* Counts shaped to exercise the paths `set_max_height` takes, not a uniform random soup:
 *
 * - `skewed` gives a few dominant symbols and a long tail, which is what makes the tree deeper
 *   than the limit in the first place - the clamping loop only runs at all when `largestBits >
 *   maxNbBits`.
 * - `flat` gives near-equal counts, where the tree is already shallow and the early exit fires.
 * - `ties` gives many identical counts, which is where the reference's ordering decisions
 *   (equal counts keep increasing symbol order) decide which symbol is promoted.
 * - `sparse` leaves holes, so `lastNonNull` is well below `maxSymbolValue`.
 */
static void fill_counts(unsigned *count, unsigned maxSymbolValue, int kind)
{
    unsigned s;
    for (s = 0; s <= maxSymbolValue; s++) {
        unsigned long long r = next_rand();
        switch (kind) {
        case 0: /* skewed: power-law tail */
            count[s] = (unsigned)(1 + (r % 8) * ((s < 4) ? 900 : 1));
            break;
        case 1: /* flat */
            count[s] = (unsigned)(1000 + r % 7);
            break;
        case 2: /* ties: only a handful of distinct values */
            count[s] = (unsigned)(1 + (r % 4) * 250);
            break;
        default: /* sparse: every third symbol absent */
            count[s] = (s % 3 == 0) ? 0 : (unsigned)(1 + r % 500);
            break;
        }
    }
    /* The builder requires at least two non-zero symbols. */
    if (count[0] == 0) count[0] = 1;
    if (count[maxSymbolValue] == 0) count[maxSymbolValue] = 1;
}

int main(void)
{
    static HUF_CElt ctable[256];
    static unsigned count[256];
    static unsigned char nbBits[256];
    size_t const wksp_size = 256 * 1024;
    void *wksp = malloc(wksp_size);
    int emitted = 0;
    int kind, trial;

    if (wksp == NULL) { fprintf(stderr, "no workspace\n"); return 1; }

    for (kind = 0; kind < 4; kind++) {
        for (trial = 0; trial < 60; trial++) {
            /* A range of alphabet sizes, including the extremes: 2 symbols and the full 256. */
            unsigned const maxSymbolValue = (trial % 5 == 0) ? 255
                                          : (trial % 5 == 1) ? 1
                                          : (unsigned)(3 + next_rand() % 252);
            /* Depth limits around the ones this crate uses (`HUF_TABLELOG_MAX` is 12 here). */
            unsigned const maxNbBits = 8 + (unsigned)(next_rand() % 5);
            size_t l;
            unsigned s;

            fill_counts(count, maxSymbolValue, kind);
            l = HUF_buildCTable_wksp(ctable, count, maxSymbolValue, maxNbBits, wksp, wksp_size);
            if (HUF_isError(l)) continue;

            for (s = 0; s <= maxSymbolValue; s++) {
                nbBits[s] = (unsigned char)ctable[s].nbBits;
            }

            /* Format: kind, maxSymbolValue, maxNbBits, then counts, then nbBits. One vector per
             * line; a reader can split on '|' and parse without a grammar. */
            printf("%d|%u|%u|", kind, maxSymbolValue, maxNbBits);
            for (s = 0; s <= maxSymbolValue; s++) printf("%u,", count[s]);
            printf("|");
            for (s = 0; s <= maxSymbolValue; s++) printf("%u,", (unsigned)nbBits[s]);
            printf("\n");
            emitted++;
        }
    }
    free(wksp);
    fprintf(stderr, "emitted %d vectors\n", emitted);
    return 0;
}
