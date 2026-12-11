/* Streaming compression with explicit Continue / Flush / End directives.
 *
 * WHY NOT THE CLI, AGAIN. `programs/zstd` never calls `ZSTD_compressStream2` with
 * `ZSTD_e_flush`: its streaming loop only knows continue and end, so a frame with intermediate
 * flushes cannot be produced through the CLI at all. The block boundaries that `ZSTD_e_flush`
 * creates are the reference's decision inside `ZSTD_compressStream_generic`, and the only way to
 * see them is to call the C API.
 *
 * WHY THE FRAME IS COMPARED BYTES, NOT SIZE. A byte-length match says nothing about where a block
 * ended: two different splittings of the same source often produce the same length. Every caller
 * of this harness compares its output with `cmp`.
 *
 * USAGE
 *   streamseq <level> <in> <out> <chunk> <mode> [after]
 *
 * The source is fed in `<chunk>`-byte pieces (the last piece is shorter). `mode` is one of:
 *
 *   continue        every piece with `ZSTD_e_continue`, then one empty `ZSTD_e_end`.
 *                   Full 128 KiB blocks are emitted as they fill; nothing else is.
 *   flush           every piece with `ZSTD_e_flush`, then one empty `ZSTD_e_end`.
 *                   Each flush closes a block at the current buffer, even a partial one.
 *   continue-flush  every piece with `ZSTD_e_continue`, then an empty `ZSTD_e_flush`; the final
 *                   empty `ZSTD_e_end` closes the frame. This is "continue chunks with a flush
 *                   between them" literally: the flush is its own call.
 *   flush-empty     one empty `ZSTD_e_flush` before any input, then `continue-flush` above.
 *                   With pieces that are a whole number of 128 KiB blocks, the flush after each
 *                   piece finds an empty buffer and must write no block at all.
 *   flush-boundary  every piece with `ZSTD_e_continue`; whenever the number of source bytes
 *                   handed over so far is an exact multiple of 128 KiB, ask for an empty
 *                   `ZSTD_e_flush`. That is a flush exactly on a full-block boundary, after
 *                   `continue` has already emitted the full block. A chunk that does not divide
 *                   the block size never hits the boundary.
 *
 * The optional `after` argument asks what the reference does after the frame has closed: it is
 * one of `continue`, `flush`, `flush-data` or `end`. Each starts a new frame - the reference resets
 * its session when `end` completes - with the three bytes `XYZ` for the first two data-carrying
 * forms, and closes that frame with an empty `end`. Without the argument the harness stops after
 * the first frame.
 *
 * The level is set through `ZSTD_c_compressionLevel`, as in `oneshot.c`; the frame checksum is on,
 * and the source size is not pledged, because a stream arriving in pieces does not know it. The
 * frame length is printed to stdout.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

#define BLOCK_MAX (128 * 1024)

static void fail(const char *what, size_t code) {
    fprintf(stderr, "%s: %s\n", what, ZSTD_getErrorName(code));
    exit(1);
}

/* One `ZSTD_compressStream2` step and everything it still owes afterwards.
 *
 * `continue` only promises some progress, so it is repeated until the piece is consumed.
 * `flush` and `end` promise maximal progress: their return value is the amount still waiting to
 * leave the internal buffer, and zero is the only complete answer. A change of directive is never
 * made while bytes are pending, which is how a caller that respects the API uses it.
 */
static void step(ZSTD_CCtx *cctx, ZSTD_outBuffer *out, const void *src, size_t len,
                 ZSTD_EndDirective directive) {
    ZSTD_inBuffer in = { src, len, 0 };
    for (;;) {
        size_t const before_in = in.pos;
        size_t const before_out = out->pos;
        size_t const r = ZSTD_compressStream2(cctx, out, &in, directive);
        if (ZSTD_isError(r)) fail("compressStream2", r);
        if (directive == ZSTD_e_continue) {
            if (in.pos == in.size) return;
        } else if (r == 0 && in.pos == in.size) {
            return;
        }
        if (in.pos == before_in && out->pos == before_out) {
            fprintf(stderr, "compressStream2 made no progress (directive %u, %zu/%zu in)\n",
                    (unsigned)directive, in.pos, in.size);
            exit(1);
        }
    }
}

int main(int argc, char **argv) {
    if (argc != 6 && argc != 7) {
        fprintf(stderr,
                "usage: %s <level> <in> <out> <chunk> <mode> [after]\n"
                "  mode: continue | flush | continue-flush | flush-empty | flush-boundary\n"
                "  after: continue | flush | flush-data | end\n",
                argv[0]);
        return 2;
    }

    int const level = atoi(argv[1]);
    size_t const chunk = (size_t)strtoull(argv[4], NULL, 10);
    char const *const mode = argv[5];
    if (chunk == 0) {
        fprintf(stderr, "chunk size must be positive\n");
        return 2;
    }

    FILE *f = fopen(argv[2], "rb");
    if (!f) { perror("in"); return 1; }
    if (fseek(f, 0, SEEK_END) != 0) { perror("seek"); return 1; }
    long const n = ftell(f);
    if (n < 0) { perror("tell"); return 1; }
    if (fseek(f, 0, SEEK_SET) != 0) { perror("seek"); return 1; }
    void *src = malloc((size_t)n ? (size_t)n : 1);
    if (!src) { fclose(f); return 1; }
    if (fread(src, 1, (size_t)n, f) != (size_t)n) { fclose(f); return 1; }
    fclose(f);

    /* Enough for the whole frame and then some: no output pressure is part of what is being
     * measured, so the caller-side slice never decides a block boundary. A flush per byte makes
     * one block per byte, whose headers alone are four bytes of output per input byte, well past
     * `ZSTD_compressBound`; the `4 * n` term covers that worst case. */
    size_t const cap = ZSTD_compressBound((size_t)n) + 4 * (size_t)n + BLOCK_MAX;
    void *dst = malloc(cap ? cap : 1);
    if (!dst) return 1;

    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    if (!cctx) return 1;
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);
    ZSTD_outBuffer out = { dst, cap, 0 };

    int const do_flush_empty = strcmp(mode, "flush-empty") == 0;
    int const do_boundary = strcmp(mode, "flush-boundary") == 0;
    int const known = strcmp(mode, "continue") == 0 || strcmp(mode, "flush") == 0
                   || strcmp(mode, "continue-flush") == 0 || do_flush_empty || do_boundary;
    if (!known) {
        fprintf(stderr, "unknown mode '%s'\n", mode);
        return 2;
    }

    if (do_flush_empty) step(cctx, &out, NULL, 0, ZSTD_e_flush);

    size_t consumed = 0;
    while (consumed < (size_t)n) {
        size_t const len = chunk < (size_t)n - consumed ? chunk : (size_t)n - consumed;
        void const *const piece = (char const *)src + consumed;
        consumed += len;
        if (strcmp(mode, "flush") == 0) {
            step(cctx, &out, piece, len, ZSTD_e_flush);
        } else {
            step(cctx, &out, piece, len, ZSTD_e_continue);
            if (strcmp(mode, "continue-flush") == 0 || do_flush_empty) {
                step(cctx, &out, NULL, 0, ZSTD_e_flush);
            } else if (do_boundary && consumed % BLOCK_MAX == 0) {
                step(cctx, &out, NULL, 0, ZSTD_e_flush);
            }
        }
    }

    step(cctx, &out, NULL, 0, ZSTD_e_end);
    if (argc == 7) {
        char const *const after = argv[6];
        if (strcmp(after, "continue") == 0) {
            step(cctx, &out, "XYZ", 3, ZSTD_e_continue);
            step(cctx, &out, NULL, 0, ZSTD_e_end);
        } else if (strcmp(after, "flush") == 0) {
            step(cctx, &out, NULL, 0, ZSTD_e_flush);
            step(cctx, &out, NULL, 0, ZSTD_e_end);
        } else if (strcmp(after, "flush-data") == 0) {
            step(cctx, &out, "XYZ", 3, ZSTD_e_flush);
            step(cctx, &out, NULL, 0, ZSTD_e_end);
        } else if (strcmp(after, "end") == 0) {
            step(cctx, &out, NULL, 0, ZSTD_e_end);
        } else {
            fprintf(stderr, "unknown after directive '%s'\n", after);
            return 2;
        }
    }
    if (out.pos == 0) {
        fprintf(stderr, "no frame was written\n");
        return 1;
    }

    FILE *o = fopen(argv[3], "wb");
    if (!o) { perror("out"); return 1; }
    if (fwrite(out.dst, 1, out.pos, o) != out.pos) { fclose(o); return 1; }
    fclose(o);
    printf("%zu\n", out.pos);

    ZSTD_freeCCtx(cctx);
    free(src);
    free(dst);
    return 0;
}
