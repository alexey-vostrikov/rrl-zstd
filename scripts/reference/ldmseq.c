/* Print `ZSTD_ldm_generateSequences` block by block, in the shape ruzstd's `ldmseq` example
 * prints, so the two outputs can be diffed line for line.
 *
 * WHY IT EXISTS. A frame comparison says two encoders disagree but not where. The long-distance
 * matcher is the one part of `--long` that can be checked on its own: it produces a list of
 * (literals, match length, offset) per block, before any entropy coding, and this prints that list.
 * On the 512 KiB and 8 MiB fixtures the list is identical to ours, which is what tells the two
 * apart: a divergence that starts inside a literal segment is the block compressor's, not the
 * finder's.
 *
 * WHAT IT NEEDS. The internal headers, so it is built with `-Ilib -Ilib/compress`, and the whole
 * input handed to `ZSTD_window_update` before the per-block calls, as `ZSTD_compressCCtx` does.
 * The LDM parameters are derived with `ZSTD_ldm_adjustParameters` from the same row
 * `ZSTD_getCParams(level, srcSize, 0)` gives, with `windowLog` set to the `--long` value.
 *
 * TWO PITFALLS, both met while writing it:
 *   - `RawSeqStore_t` is {seq, pos, posInSequence, size, capacity} - not {seq, size, capacity, ...}.
 *     A positional initializer in the obvious order sets capacity to 0, and then the generate loop
 *     never runs and the harness prints zero sequences for every input, which reads as "the
 *     reference finds nothing" rather than "the harness is wrong".
 *   - the running position in the printout starts at the block start, not at zero; printing from
 *     zero makes the first block agree and every later one look different while the sequences
 *     themselves are equal.
 *
 * usage: ldmseq <level> <windowLog> <file> [blockSize]
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "zstd.h"
#include "compress/zstd_compress_internal.h"
#include "compress/zstd_ldm.h"

int main(int argc, char** argv)
{
    if (argc < 4) {
        fprintf(stderr, "usage: %s <level> <windowLog> <file> [blockSize]\n", argv[0]);
        return 2;
    }
    int const level = atoi(argv[1]);
    unsigned const windowLog = (unsigned)atoi(argv[2]);
    char const* path = argv[3];
    size_t const blockSize = (argc > 4) ? (size_t)atol(argv[4]) : 128 * 1024;

    FILE* f = fopen(path, "rb");
    if (!f) { perror(path); return 2; }
    fseek(f, 0, SEEK_END);
    long const flen = ftell(f);
    fseek(f, 0, SEEK_SET);
    size_t const srcSize = (size_t)flen;
    void* data = malloc(srcSize ? srcSize : 1);
    if (!data || fread(data, 1, srcSize, f) != srcSize) { perror("read"); return 2; }
    fclose(f);

    ZSTD_compressionParameters cParams = ZSTD_getCParams(level, srcSize, 0);
    cParams.windowLog = windowLog;

    ldmParams_t ldm;
    memset(&ldm, 0, sizeof ldm);
    ldm.enableLdm = ZSTD_ps_enable;
    ZSTD_ldm_adjustParameters(&ldm, &cParams);

    ldmState_t st;
    memset(&st, 0, sizeof st);
    ZSTD_window_init(&st.window);
    size_t const hsize = (size_t)1 << ldm.hashLog;
    st.hashTable = (ldmEntry_t*)calloc(hsize, sizeof(ldmEntry_t));
    size_t const nbuckets = (size_t)1 << (ldm.hashLog - ldm.bucketSizeLog);
    st.bucketOffsets = (BYTE*)calloc(nbuckets, 1);
    st.loadedDictEnd = 0;
    if (!st.hashTable || !st.bucketOffsets) { fprintf(stderr, "oom\n"); return 2; }

    ZSTD_window_update(&st.window, data, srcSize, /* forceNonContiguous */ 0);

    size_t const cap = ZSTD_ldm_getMaxNbSeq(ldm, blockSize);
    rawSeq* seqs = (rawSeq*)calloc(cap ? cap : 1, sizeof(rawSeq));
    RawSeqStore_t store = { seqs, /*pos*/ 0, /*posInSequence*/ 0, /*size*/ 0, /*capacity*/ cap };

    for (size_t pos = 0; pos < srcSize; ) {
        size_t const take = (blockSize < srcSize - pos) ? blockSize : srcSize - pos;
        store.size = 0;
        store.pos = 0;
        store.posInSequence = 0;
        size_t const rc = ZSTD_ldm_generateSequences(&st, &store, &ldm,
                                                     (BYTE const*)data + pos, take);
        if (ZSTD_isError(rc)) {
            fprintf(stderr, "generateSequences: %s\n", ZSTD_getErrorName(rc));
            return 1;
        }
        printf("BLOCK at %zu size %zu seqs %zu\n", pos, take, store.size);
        U32 at = (U32)pos;
        for (size_t i = 0; i < store.size; i++) {
            printf("  lit=%u ml=%u off=%u  -> lit_end=%u match_end=%u\n",
                   seqs[i].litLength, seqs[i].matchLength, seqs[i].offset,
                   at + seqs[i].litLength,
                   at + seqs[i].litLength + seqs[i].matchLength);
            at += seqs[i].litLength + seqs[i].matchLength;
        }
        pos += take;
    }
    return 0;
}
