/* Streaming compression call-by-call: what `ZSTD_compressStream2` returns and moves.
 *
 * WHY NOT streamseq.c. `streamseq.c` drives a sane caller: it repeats a directive until the
 * piece is consumed and the internal buffer is empty, then reports only the final frame. The
 * questions this harness answers are about the individual call: exactly what the return value
 * is when the input is shorter than a block, when a `Continue` is empty, when the output is
 * full, and what the reference does with a `Continue` after an `End` that could not finish.
 * Those are invisible once a loop has run them to completion.
 *
 * USAGE
 *   streamreturn <level> <in> <out> <outcap> <script>
 *
 * The source file is fed strictly in the order the script asks for bytes; every step takes the
 * next `<n>` bytes from it. `script` is a semicolon-separated list of steps, each of which is one
 * `ZSTD_compressStream2` call:
 *
 *   c:<n>   ZSTD_e_continue with the next <n> bytes (n may be 0)
 *   f:<n>   ZSTD_e_flush    with the next <n> bytes (n may be 0)
 *   e:<n>   ZSTD_e_end      with the next <n> bytes (n may be 0)
 *   r:<m>   ZSTD_CCtx_reset with directive <m>; <m> is one of
 *             s  ZSTD_reset_session_only
 *             p  ZSTD_reset_parameters
 *             a  ZSTD_reset_session_and_parameters
 *           A reset moves no input and writes no output. It gets its own line:
 *             call <i> reset <m> ret ok|err:<name>
 *           so a rejected reset can be told apart from a rejected compression call.
 *
 * The output buffer has a fixed capacity `<outcap>` and its position starts at zero on every
 * call; whatever a call produced is appended to `<out>`. No step is repeated - the script is
 * the caller, including its mistakes. A step that the reference rejects prints `error` and the
 * name, and the run continues with the next step unless the error left the context unusable.
 *
 * One line per call, stable enough to compare with a Rust trace:
 *
 *   call <i> dir <c|f|e> in <size> in.pos <pos> out <cap> out.pos <pos> ret <value>
 *   call <i> reset <s|p|a> ret ok|err:<name>
 *
 * `ret` is the return value for a successful call, `err:<name>` for a rejected one, and `-` when
 * the error is not a zstd error. The final line `frame <bytes>` is the accumulated output size.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

static unsigned char *src;
static size_t src_len;
static size_t src_pos;

static FILE *out_file;

static size_t write_frame(const void *data, size_t len) {
    if (len == 0) return 0;
    if (fwrite(data, 1, len, out_file) != len) {
        perror("out");
        exit(1);
    }
    return len;
}

int main(int argc, char **argv) {
    if (argc != 6) {
        fprintf(stderr, "usage: %s <level> <in> <out> <outcap> <script>\n"
                        "  step: c:<n> | f:<n> | e:<n> | r:<s|p|a>  (semicolon-separated)\n",
                argv[0]);
        return 2;
    }
    int const level = atoi(argv[1]);
    size_t const outcap = (size_t)strtoull(argv[4], NULL, 10);

    FILE *f = fopen(argv[2], "rb");
    if (!f) { perror("in"); return 1; }
    if (fseek(f, 0, SEEK_END) != 0) { perror("seek"); return 1; }
    long const n = ftell(f);
    if (n < 0 || fseek(f, 0, SEEK_SET) != 0) { perror("seek"); return 1; }
    src_len = (size_t)n;
    src = malloc(src_len ? src_len : 1);
    if (!src) { fclose(f); return 1; }
    if (fread(src, 1, src_len, f) != src_len) { fclose(f); return 1; }
    fclose(f);

    void *dst = malloc(outcap ? outcap : 1);
    if (!dst) return 1;
    out_file = fopen(argv[3], "wb");
    if (!out_file) { perror("out"); return 1; }

    ZSTD_CCtx *cctx = ZSTD_createCCtx();
    if (!cctx) return 1;
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(cctx, ZSTD_c_checksumFlag, 1);

    size_t frame_bytes = 0;
    unsigned call = 0;
    char const *step = argv[5];
    while (*step) {
        char const *end = strchr(step, ';');
        size_t const len = end ? (size_t)(end - step) : strlen(step);
        char buf[64];
        if (len >= sizeof(buf)) { fprintf(stderr, "step too long\n"); return 2; }
        memcpy(buf, step, len);
        buf[len] = 0;
        char dir = 0;
        unsigned long long count = 0;
        if (sscanf(buf, " %c:", &dir) != 1
            || (dir != 'c' && dir != 'f' && dir != 'e' && dir != 'r')) {
            fprintf(stderr, "bad step '%s'\n", buf);
            return 2;
        }
        if (dir == 'r') {
            char mode = 0;
            ZSTD_ResetDirective reset;
            if (sscanf(buf, " r:%c", &mode) != 1) {
                fprintf(stderr, "bad reset step '%s'\n", buf);
                return 2;
            }
            if (mode == 's') reset = ZSTD_reset_session_only;
            else if (mode == 'p') reset = ZSTD_reset_parameters;
            else if (mode == 'a') reset = ZSTD_reset_session_and_parameters;
            else { fprintf(stderr, "bad reset mode '%s'\n", buf); return 2; }
            size_t const rr = ZSTD_CCtx_reset(cctx, reset);
            printf("call %u reset %c ret ", call++, mode);
            if (ZSTD_isError(rr)) printf("err:%s\n", ZSTD_getErrorName(rr));
            else printf("ok\n");
            if (!end) break;
            step = end + 1;
            continue;
        }
        if (sscanf(buf, " %c:%llu", &dir, &count) != 2) {
            fprintf(stderr, "bad step '%s'\n", buf);
            return 2;
        }
        if ((size_t)count > src_len - src_pos) {
            fprintf(stderr, "step asks %llu bytes, only %zu left\n", count, src_len - src_pos);
            return 2;
        }
        ZSTD_EndDirective const directive = dir == 'c' ? ZSTD_e_continue
                                            : dir == 'f' ? ZSTD_e_flush
                                                         : ZSTD_e_end;
        ZSTD_inBuffer in = { src + src_pos, (size_t)count, 0 };
        ZSTD_outBuffer out = { dst, outcap, 0 };
        size_t const r = ZSTD_compressStream2(cctx, &out, &in, directive);
        src_pos += in.pos;
        frame_bytes += write_frame(dst, out.pos);
        printf("call %u dir %c in %llu in.pos %zu out %zu out.pos %zu ret ",
               call++, dir, count, in.pos, outcap, out.pos);
        if (ZSTD_isError(r)) {
            printf("err:%s\n", ZSTD_getErrorName(r));
        } else {
            printf("%zu\n", r);
        }
        if (!end) break;
        step = end + 1;
    }
    printf("frame %zu\n", frame_bytes);

    fclose(out_file);
    ZSTD_freeCCtx(cctx);
    free(dst);
    free(src);
    return 0;
}
