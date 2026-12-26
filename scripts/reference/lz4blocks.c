/* Drives liblz4 1.10.0's streaming compressor for the raw-block golden fixtures.
 *
 * zstd 1.6.0's `FIO_compressLz4Frame` links liblz4 and uses only LZ4F's frame API; it
 * has no path for an lz4 dictionary or prefix. The oracle for `Fast::compress` is
 * therefore the same liblz4 stream API (`LZ4_compress_fast_continue`) that LZ4F calls
 * internally: external-dictionary mode when `dict` is separate memory, and prefix mode
 * when `dict` is copied immediately before `src` (the mode field in the request).
 *
 * Build:  cc -O2 -I "$LZ4_SRC/lib" -o lz4blocks scripts/reference/lz4blocks.c
 * Run:    lz4blocks req.bin out.bin
 * The request/response format is the one written and consumed by
 * `scripts/reference/lz4blockfixtures.py`.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include "lz4.c"

static void die(const char *msg) { fprintf(stderr, "lz4blocks: %s\n", msg); exit(1); }
static void *xmalloc(size_t n) { void *p = malloc(n ? n : 1); if (!p) die("oom"); return p; }
static uint32_t rd32(FILE *f) { uint8_t b[4]; if (fread(b,1,4,f)!=4) die("short read"); return (uint32_t)b[0] | ((uint32_t)b[1]<<8) | ((uint32_t)b[2]<<16) | ((uint32_t)b[3]<<24); }
static uint8_t rd8(FILE *f) { uint8_t b; if (fread(&b,1,1,f)!=1) die("short read"); return b; }
static void wr32(FILE *f, uint32_t v) { uint8_t b[4] = { v&255, (v>>8)&255, (v>>16)&255, (v>>24)&255 }; if (fwrite(b,1,4,f)!=4) die("short write"); }
static void wr8(FILE *f, uint8_t v) { if (fwrite(&v,1,1,f)!=1) die("short write"); }
static uint8_t *rdbytes(FILE *f, uint32_t n) { uint8_t *p = xmalloc(n); if (n && fread(p,1,n,f)!=n) die("short read"); return p; }
static void wrbytes(FILE *f, const uint8_t *p, uint32_t n) { if (n && fwrite(p,1,n,f)!=n) die("short write"); }

static void run_block(LZ4_stream_t *stream, const uint8_t *dict, uint32_t dlen,
                      const uint8_t *src, uint32_t slen, uint32_t cap, uint32_t accel,
                      uint8_t mode, int *out_len, uint8_t **out)
{
    LZ4_stream_t_internal *st = &stream->internal_donotuse;
    uint8_t *buf = NULL;
    const uint8_t *source = src;
    if (mode == 0) {
        st->dictionary = (dlen ? dict : NULL);
        st->dictSize = dlen;
        st->dictCtx = NULL;
    } else {
        buf = xmalloc((size_t)dlen + slen);
        if (dlen) memcpy(buf, dict, dlen);
        if (slen) memcpy(buf + dlen, src, slen);
        st->dictionary = buf;
        st->dictSize = dlen;
        st->dictCtx = NULL;
        source = buf + dlen;
    }
    size_t alloc = (size_t)cap + 64;
    if (alloc < 64) alloc = 64;
    uint8_t *dst = xmalloc(alloc);
    int r = LZ4_compress_fast_continue(stream, (const char*)source, (char*)dst,
                                       (int)slen, (int)cap, (int)accel);
    if (buf) free(buf);
    if (r < 0) die("negative result");
    if (r == 0) {
        *out_len = 0; *out = NULL; free(dst);
    } else {
        *out_len = r; *out = dst;
    }
}

int main(int argc, char **argv) {
    if (argc != 3) { fprintf(stderr, "usage: %s req.bin out.bin\n", argv[0]); return 2; }
    FILE *in = fopen(argv[1], "rb");
    if (!in) die("open req");
    uint8_t magic[8]; if (fread(magic,1,8,in)!=8) die("magic");
    if (memcmp(magic, "LZ4RQ01\0", 8) != 0) die("bad req magic");
    FILE *out = fopen(argv[2], "wb");
    if (!out) die("open out");
    uint8_t omagic[8] = {'L','Z','4','F','X','0','1',0};
    fwrite(omagic,1,8,out);
    uint32_t nrec = rd32(in);
    wr32(out, nrec);
    for (uint32_t ri=0; ri<nrec; ri++) {
        uint8_t kind = rd8(in);
        uint32_t nlen = rd32(in);
        uint8_t *name = rdbytes(in, nlen);
        wr8(out, kind); wr32(out, nlen); wrbytes(out, name, nlen); free(name);
        if (kind == 0) {
            uint32_t nblocks = rd32(in);
            LZ4_stream_t stream;
            LZ4_initStream(&stream, sizeof(stream));
            wr32(out, nblocks);
            for (uint32_t bi=0; bi<nblocks; bi++) {
                uint32_t dlen = rd32(in); uint8_t *dict = rdbytes(in, dlen);
                uint32_t slen = rd32(in); uint8_t *src = rdbytes(in, slen);
                uint32_t cap = rd32(in); uint32_t accel = rd32(in); uint8_t mode = rd8(in);
                int olen = 0; uint8_t *obytes = NULL;
                run_block(&stream, dict, dlen, src, slen, cap, accel, mode, &olen, &obytes);
                wr32(out, dlen); wrbytes(out, dict, dlen);
                wr32(out, slen); wrbytes(out, src, slen);
                wr32(out, cap); wr32(out, accel);
                if (obytes) { wr8(out, 1); wr32(out, (uint32_t)olen); wrbytes(out, obytes, (uint32_t)olen); free(obytes); }
                else { wr8(out, 0); }
                free(dict); free(src);
            }
        } else if (kind == 1) {
            uint32_t dlen = rd32(in); uint8_t *dict = rdbytes(in, dlen);
            uint32_t slen = rd32(in); uint8_t *src = rdbytes(in, slen);
            uint32_t accel = rd32(in); uint32_t cap_lo = rd32(in); uint32_t cap_hi = rd32(in);
            uint32_t min_cap = 0; uint32_t base_len = 0; uint8_t *base = NULL;
            int seen_some = 0;
            for (uint32_t cap = cap_lo; cap <= cap_hi; cap++) {
                LZ4_stream_t stream; LZ4_initStream(&stream, sizeof(stream));
                int olen=0; uint8_t *ob=NULL;
                run_block(&stream, dict, dlen, src, slen, cap, accel, 0, &olen, &ob);
                if (ob) {
                    if (!seen_some) { seen_some = 1; min_cap = cap; base_len = (uint32_t)olen; base = ob; }
                    else {
                        if ((uint32_t)olen != base_len || memcmp(ob, base, base_len) != 0)
                            die("sweep non-monotonic bytes");
                        free(ob);
                    }
                } else if (seen_some) {
                    die("sweep non-monotonic acceptance");
                }
                if (cap == cap_hi) break;
            }
            if (!seen_some) die("sweep never accepted");
            wr32(out, dlen); wrbytes(out, dict, dlen);
            wr32(out, slen); wrbytes(out, src, slen);
            wr32(out, accel); wr32(out, cap_lo); wr32(out, cap_hi);
            wr32(out, min_cap); wr32(out, base_len); wrbytes(out, base, base_len);
            free(dict); free(src); free(base);
        } else die("bad kind");
    }
    fclose(in); fclose(out);
    return 0;
}
