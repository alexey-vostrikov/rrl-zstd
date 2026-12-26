/*
 * One-shot decompression oracle for the legacy fixtures.
 *
 * WHY NOT JUST `zstd -d -c`. The reference CLI has a single decompression path,
 * `ZSTD_decompressStream`, and upstream's legacy stream dispatcher
 * (`ZSTD_decompressLegacyStream` in lib/legacy/zstd_legacy.h) returns
 * `ERROR(version_unsupported)` for v0.1, v0.2 and v0.3. The one-shot dispatcher
 * (`ZSTD_decompressLegacy`) does have cases for those versions. So the CLI reads
 * v0.4-v0.8, while this helper, using the same reference libzstd and its one-shot
 * API, reads all eight fixtures.
 *
 * BUILD (see docs/legacy-oracle.md and ruzstd/tests/fixtures/legacy/README.md):
 *   R=$HOME/.cache/rrl-zstd-ref/1.6.0-legacy
 *   make -C "$R/lib" libzstd.a ZSTD_LEGACY_SUPPORT=1 -j3
 *   cc -O2 -I"$R/lib" scripts/legacy-oneshot.c "$R/lib/libzstd.a" -pthread \
 *      -o "$R/programs/legacy-oneshot"
 *
 * USAGE: legacy-oneshot FRAME > DECOMPRESSED
 * Exit 0 on success, 1 on a decoding error, 2 on usage or I/O error.
 */
#include <stdio.h>
#include <stdlib.h>

#include <zstd.h>
#include <zstd_errors.h>

static unsigned char *read_file(const char *path, size_t *size)
{
    FILE *file = fopen(path, "rb");
    unsigned char *data;
    long length;

    if (file == NULL) {
        perror(path);
        return NULL;
    }
    if (fseek(file, 0, SEEK_END) != 0 || (length = ftell(file)) < 0 ||
        fseek(file, 0, SEEK_SET) != 0) {
        perror(path);
        fclose(file);
        return NULL;
    }
    data = malloc((size_t)length + 1);
    if (data == NULL) {
        fclose(file);
        return NULL;
    }
    if (fread(data, 1, (size_t)length, file) != (size_t)length) {
        perror(path);
        free(data);
        fclose(file);
        return NULL;
    }
    fclose(file);
    *size = (size_t)length;
    return data;
}

int main(int argc, char **argv)
{
    unsigned char *src;
    size_t src_size;
    unsigned long long known;
    size_t capacity;
    unsigned char *dst;

    if (argc != 2) {
        fprintf(stderr, "usage: %s FRAME\n", argv[0]);
        return 2;
    }
    src = read_file(argv[1], &src_size);
    if (src == NULL)
        return 2;

    known = ZSTD_getFrameContentSize(src, src_size);
    if (known != ZSTD_CONTENTSIZE_UNKNOWN && known != ZSTD_CONTENTSIZE_ERROR)
        capacity = (size_t)known;
    else
        capacity = src_size * 8 + 1024;

    for (;;) {
        size_t result;

        dst = malloc(capacity == 0 ? 1 : capacity);
        if (dst == NULL) {
            free(src);
            return 2;
        }
        result = ZSTD_decompress(dst, capacity, src, src_size);
        if (!ZSTD_isError(result)) {
            if (fwrite(dst, 1, result, stdout) != result) {
                free(dst);
                free(src);
                return 2;
            }
            free(dst);
            free(src);
            return 0;
        }
        free(dst);
        if (ZSTD_getErrorCode(result) != ZSTD_error_dstSize_tooSmall ||
            capacity > ((size_t)-1) / 2) {
            fprintf(stderr, "%s: %s\n", argv[1], ZSTD_getErrorName(result));
            free(src);
            return 1;
        }
        capacity *= 2;
    }
}
