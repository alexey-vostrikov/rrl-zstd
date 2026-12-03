/* Dump the reference's price model, so the port can be pinned against numbers that came out of
 * 1.6.0 rather than against a re-derivation of the same arithmetic.
 *
 * `zstd_opt.c` keeps `ZSTD_rescaleFreqs`, `ZSTD_litLengthPrice` and `ZSTD_getMatchPrice` static, so
 * this file includes the translation unit and then wraps them. Build it WITHOUT zstd_opt.c in the
 * source list, or every symbol is defined twice:
 *
 *   cc -O2 -Ilib -Ilib/common -Ilib/compress $(ls lib/common/*.c lib/compress/*.c \
 *      lib/decompress/*.c | grep -v zstd_opt.c) opt_price_dump.c run_opt_price_dump.c -lpthread
 *
 * The model is seeded from the source it is given, exactly as a first block would seed it.
 */
#include <stdio.h>
#include <string.h>
#include "zstd_compress_internal.h"

/* Expose the static price model for a value table. */
void ZSTD_optDumpForTest(unsigned literalMode, unsigned nbLit, const char* lits, unsigned optLevel);

#include "zstd_opt.c"

void ZSTD_optDumpForTest(unsigned literalMode, unsigned nbLit, const char* lits, unsigned optLevel)
{
    optState_t st;
    static unsigned litFreq[256], llFreq[MaxLL+1], mlFreq[MaxML+1], ofFreq[MaxOff+1];
    static ZSTD_optimal_t priceTable[ZSTD_OPT_SIZE];
    static ZSTD_match_t matchTable[ZSTD_OPT_NUM+1];
    unsigned i;
    ZSTD_memset(&st, 0, sizeof(st));
    ZSTD_memset(litFreq, 0, sizeof(litFreq));
    ZSTD_memset(llFreq, 0, sizeof(llFreq));
    ZSTD_memset(mlFreq, 0, sizeof(mlFreq));
    ZSTD_memset(ofFreq, 0, sizeof(ofFreq));
    st.literalCompressionMode = (ZSTD_paramSwitch_e)literalMode;
    st.litFreq = litFreq;
    st.litLengthFreq = llFreq;
    st.matchLengthFreq = mlFreq;
    st.offCodeFreq = ofFreq;
    st.priceTable = priceTable;
    st.matchTable = matchTable;
    ZSTD_rescaleFreqs(&st, (const BYTE*)lits, nbLit, (int)optLevel);
    printf("OPT priceType=%u litSum=%u llSum=%u mlSum=%u ofSum=%u\n",
           (unsigned)st.priceType, st.litSum, st.litLengthSum, st.matchLengthSum, st.offCodeSum);
    printf("OPT base lit=%u ll=%u ml=%u of=%u\n",
           st.litSumBasePrice, st.litLengthSumBasePrice, st.matchLengthSumBasePrice, st.offCodeSumBasePrice);
    {
        unsigned ll;
        for (ll = 0; ll <= MaxLL; ll++)
            printf("OPT llprice %u %u\n", ll, ZSTD_litLengthPrice(ll, &st, (int)optLevel));
    }
    {
        unsigned off;
        unsigned offs[] = {1,2,3,4,5,8,9,16,17,256,257,1000,2097153};
        for (off = 0; off < sizeof(offs)/sizeof(offs[0]); off++) {
            unsigned ml;
            unsigned mls[] = {4,5,6,19,20,100,500};
            for (ml = 0; ml < sizeof(mls)/sizeof(mls[0]); ml++)
                printf("OPT mprice %u %u %u\n", offs[off], mls[ml],
                       ZSTD_getMatchPrice(offs[off], mls[ml], &st, (int)optLevel));
        }
    }
    printf("OPT litcost %u\n", ZSTD_rawLiteralsCost((const BYTE*)lits, nbLit, &st, (int)optLevel));
    for (i = 0; i <= MaxLL; i++) printf("OPT llcode %u %u\n", i, ZSTD_LLcode(i));
    for (i = 0; i <= 200; i++) printf("OPT mlcode %u %u\n", i, ZSTD_MLcode(i));
    for (i = 0; i < 40; i++) printf("OPT hb %u %u %u\n", i, ZSTD_bitWeight(i), ZSTD_fracWeight(i));
}
