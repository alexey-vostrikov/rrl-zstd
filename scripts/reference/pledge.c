/* A pledged source size through `ZSTD_compressStream2`: what the frame says and what happens
 * when the promise is broken.
 *
 * WHY THIS ORACLE. The one-shot `FrameCompressor` and the streaming API both have to reproduce a
 * rule that is not obvious from `zstd.h`: a first call that is already `End` **replaces** the
 * pledge with its own input size, while a stream initialized by `Continue`/`Flush` keeps the
 * pledge and refuses an `End` at any other total with `Src size is incorrect`. Guessing either
 * half from the other is how the library came to truncate a source silently while the CLI
 * happened to be right.
 *
 * USAGE
 *   pledge <level> <mode> <pledged> <in> <out>
 *
 *   mode     `end`            one `ZSTD_e_end` with the whole input (the one-shot shape)
 *            `continue-end`   `ZSTD_e_continue` with the whole input, then an empty `ZSTD_e_end`
 *   pledged  a decimal byte count, or `unknown` for `ZSTD_CONTENTSIZE_UNKNOWN`
 *
 * OUTPUT, one line, stable enough to parse:
 *
 *   pledged <token> actual <n> fhd <hh|none> frame <n> error <name|none>
 *
 * `fhd` is the frame header descriptor, the byte after the four magic bytes. `frame` is the number
 * of bytes written to <out>, including any partial output before an error. The checksum is on,
 * because that is this port's default and the frames are compared byte for byte.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

int main(int argc, char **argv) {
    if (argc != 6) {
        fprintf(stderr, "usage: %s <level> <end|continue-end> <pledged|unknown> <in> <out>\n",
                argv[0]);
        return 2;
    }
    int const level = atoi(argv[1]);
    int const continue_end = strcmp(argv[2], "continue-end") == 0;
    if (!continue_end && strcmp(argv[2], "end") != 0) {
        fprintf(stderr, "bad mode '%s'\n", argv[2]);
        return 2;
    }
    unsigned long long pledged;
    if (strcmp(argv[3], "unknown") == 0) {
        pledged = ZSTD_CONTENTSIZE_UNKNOWN;
    } else {
        pledged = strtoull(argv[3], NULL, 10);
    }

    FILE *f = fopen(argv[4], "rb");
    if (!f) { perror("in"); return 1; }
    if (fseek(f, 0, SEEK_END) != 0) { perror("seek"); return 1; }
    long const n = ftell(f);
    if (n < 0 || fseek(f, 0, SEEK_SET) != 0) { perror("seek"); return 1; }
    size_t const src_len = (size_t)n;
    void *src = malloc(src_len ? src_len : 1);
    if (!src) { fclose(f); return 1; }
    if (src_len && fread(src, 1, src_len, f) != src_len) { fclose(f); return 1; }
    fclose(f);

    size_t cap = ZSTD_compressBound(src_len) + 1024;
    void *dst = malloc(cap ? cap : 1);
    if (!dst) return 1;

    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    if (!cctx) return 1;
    size_t r = ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    if (!ZSTD_isError(r)) r = ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);
    if (!ZSTD_isError(r)) r = ZSTD_CCtx_setPledgedSrcSize(cctx, pledged);
    if (ZSTD_isError(r)) {
        printf("pledged %s actual %zu fhd none frame 0 error %s\n",
               argv[3], src_len, ZSTD_getErrorName(r));
        ZSTD_freeCCtx(cctx);
        free(dst);
        free(src);
        return 0;
    }

    size_t produced = 0;
    const char *error = "none";
    if (continue_end) {
        ZSTD_inBuffer in = { src, src_len, 0 };
        ZSTD_outBuffer out = { dst, cap, 0 };
        r = ZSTD_compressStream2(cctx, &out, &in, ZSTD_e_continue);
        produced += out.pos;
        if (ZSTD_isError(r)) {
            error = ZSTD_getErrorName(r);
        } else {
            ZSTD_inBuffer end_in = { NULL, 0, 0 };
            ZSTD_outBuffer end_out = { (char *)dst + produced, cap - produced, 0 };
            r = ZSTD_compressStream2(cctx, &end_out, &end_in, ZSTD_e_end);
            produced += end_out.pos;
            if (ZSTD_isError(r)) error = ZSTD_getErrorName(r);
        }
    } else {
        ZSTD_inBuffer in = { src, src_len, 0 };
        ZSTD_outBuffer out = { dst, cap, 0 };
        r = ZSTD_compressStream2(cctx, &out, &in, ZSTD_e_end);
        produced += out.pos;
        if (ZSTD_isError(r)) error = ZSTD_getErrorName(r);
    }

    FILE *o = fopen(argv[5], "wb");
    if (!o) { perror("out"); return 1; }
    if (produced && fwrite(dst, 1, produced, o) != produced) { fclose(o); return 1; }
    fclose(o);

    if (produced >= 5 && ((unsigned char *)dst)[0] == 0x28) {
        printf("pledged %s actual %zu fhd %02x frame %zu error %s\n",
               argv[3], src_len, ((unsigned char *)dst)[4], produced, error);
    } else {
        printf("pledged %s actual %zu fhd none frame %zu error %s\n",
               argv[3], src_len, produced, error);
    }

    ZSTD_freeCCtx(cctx);
    free(dst);
    free(src);
    return 0;
}
