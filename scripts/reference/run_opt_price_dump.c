/* Driver for `opt_price_dump.c`: seed the model on a skewed 4 KiB source and print every price the
 * port pins. Build it together with the dump and the library minus `zstd_opt.c`; see the comment at
 * the top of `opt_price_dump.c` for the exact command.
 *
 * The source is deliberately skewed: a uniform input would give every symbol the same weight and
 * hide a wrong frequency table behind a symmetric answer.
 */
#include <stdio.h>
#include <string.h>

void ZSTD_optDumpForTest(unsigned, unsigned, const char*, unsigned);

int main(void) {
    static char lits[4096];
    unsigned i;
    for (i = 0; i < sizeof(lits); i++) lits[i] = (char)("etaoin shrdlu"[i % 13]);
    printf("### BIG opt1\n");
    ZSTD_optDumpForTest(1, 4096, lits, 1);
    printf("### BIG opt0\n");
    ZSTD_optDumpForTest(1, 4096, lits, 0);
    printf("### BIG opt2\n");
    ZSTD_optDumpForTest(1, 4096, lits, 2);
    printf("### TINY opt1\n");
    ZSTD_optDumpForTest(1, 3, "abc", 1);
    printf("### RAW opt1\n");
    ZSTD_optDumpForTest(2, 4096, lits, 1);
    return 0;
}
