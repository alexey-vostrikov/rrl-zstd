# Row-based match finder, zstd 1.6.0

Specification of the match finder that replaces the hash chain for the greedy, lazy and lazy2
strategies in 1.6.0, taken from `lib/compress/zstd_lazy.c` and verified against the built reference
where a value could be checked. This file exists because the implementation needs facts that cannot
be recovered by reading a sequence diff, and re-deriving them costs a session.

## When it is used

```c
static int ZSTD_rowMatchFinderSupported(strategy)   /* greedy, lazy, lazy2 */
static ZSTD_ParamSwitch_e ZSTD_resolveRowMatchFinderMode(mode, cParams) {
    if (mode != ZSTD_ps_auto) return mode;
    mode = ZSTD_ps_disable;
    if (!ZSTD_rowMatchFinderSupported(cParams->strategy)) return mode;
    if (cParams->windowLog > 14) mode = ZSTD_ps_enable;
    return mode;
}
```

So: strategies `greedy`, `lazy`, `lazy2` - levels 5 through 12 in 1.6.0 - and only when
`windowLog > 14`, which holds for every input this project measures. Fast and double-fast never use
it. The chain table is not allocated at all in that case
(`ZSTD_allocateChainTable` returns 0).

## Geometry

```c
rowLog     = BOUNDED(4, searchLog, 6);   /* rows of 16, 32 or 64 entries */
rowMask    = (1u << rowLog) - 1;
rowEntries = 1u << rowLog;
groupWidth = 64 / rowEntries;            /* 4, 2 or 1 */
rowHashLog = hashLog - rowLog;
```

The hash is computed over `mls = MIN(minMatch, 6)` bytes - note the cap at six, while the chain path
uses `minMatch` unmodified - with **`hBits = rowHashLog + 8`**, that is eight extra bits carried to
form the tag:

```c
hash    = ZSTD_hashPtrSalted(ip, rowHashLog + ZSTD_ROW_HASH_TAG_BITS, mls, hashSalt);
relRow  = (hash >> 8) << rowLog;      /* ZSTD_ROW_HASH_TAG_BITS == 8 */
tag     = hash & 0xFF;
row     = hashTable + relRow;         /* rowEntries u32 positions */
tagRow  = tagTable + relRow;          /* rowEntries u8 tags */
```

`tagRow[0]` is not a tag: it holds the row's write cursor.

Measured on a 400 KB input, which is the large size band:

| level | strategy | searchLog | rowLog | rowEntries | mls |
|---:|---|---:|---:|---:|---:|
| 5 | greedy | 3 | 4 | 16 | 5 |
| 6 | lazy | 3 | 4 | 16 | 5 |
| 7 | lazy | 4 | 4 | 16 | 5 |
| 8 | lazy2 | 4 | 4 | 16 | 5 |
| 9 | lazy2 | 4 | 4 | 16 | 5 |
| 10 | lazy2 | 5 | 5 | 32 | 5 |
| 11 | lazy2 | 6 | 6 | 64 | 5 |
| 12 | lazy2 | 6 | 6 | 64 | 5 |

## The salt

The row finder salts its hash, so the mapping from bytes to rows is not the plain `ZSTD_hashPtr`.
`ZSTD_advanceHashSalt` runs on every match-state reset:

```c
hashSalt = ZSTD_bitmix(hashSalt, 8) ^ ZSTD_bitmix(hashSaltEntropy, 4);
```

with `hashSalt = hashSaltEntropy = 0` on a fresh context, `hashSaltEntropy` accumulated during the
frame (`ms->hashSaltEntropy += hash` at each search) and consumed at the *next* reset. Within one
frame the salt is therefore a constant.

**Verified value**, printed by the built 1.6.0 on a fresh context and matching the computation bit
for bit:

```
hashSalt = 0x835892b4bb2cae74
```

The salted hash differs from the plain one in the `^ s` term:

```c
ZSTD_hash5(u, h, s) { return (((u << 24) * prime5bytes) ^ s) >> (64 - h); }
ZSTD_hash4(u, h, s) { return ((u * prime4bytes) ^ s) >> (32 - h); }
```

`prime5bytes = 889523592379`, `prime4bytes = 2654435761`, `prime6bytes = 227718039650203`,
`prime7bytes = 58295818150454627`, `prime8bytes = 0xCF1BBCDCB7A56463`.

### Control values for the salted hash

Computed with the C formulas by two independent means (a C program and a re-derivation) and equal
under both, with `s = 0x835892b4bb2cae74` and `hBits = 18`. They are the regression values the Rust
port has to reproduce exactly:

```
ZSTD_hash5(0x0000000123456789, 18, s) = 79603
ZSTD_hash5(0x0000deadbeefcafe, 18, s) = 105666
ZSTD_hash5(0x0000000011223344, 18, s) = 201605
ZSTD_hash5(0x0000ffffffffffff, 18, s) = 184051

ZSTD_hash4(0x01234567, 18, (U32)s) = 77300
ZSTD_hash4(0xdeadbeef, 18, (U32)s) = 40529
ZSTD_hash4(0x00112233, 18, (U32)s) = 78701
ZSTD_hash4(0xffffffff, 18, (U32)s) = 224144
```

Note that `ZSTD_hash4` salts with the low 32 bits only and hashes in 32-bit arithmetic, while the
five-byte and longer forms stay 64-bit.

## Insertion

`ZSTD_row_nextIndex` cycles backwards from `rowMask` to 1, never returning slot 0:

```c
next = (*tagRow - 1) & rowMask;
next += (next == 0) ? rowMask : 0;
*tagRow = next;
```

and the write is `tagRow[pos] = tag; row[pos] = idx;`.

Insertion skips positions inside long matches, but only when the hash cache is in use (the normal
case; a dictionary load inserts everything):

```c
kSkipThreshold = 384;  kMaxMatchStartPositionsToUpdate = 96;  kMaxMatchEndPositionsToUpdate = 32;

if (target - idx > kSkipThreshold) {
    insert(idx, idx + 96);              /* the head of the run */
    idx = target - 32;                  /* the tail, 32 positions before the cursor */
    fillHashCache(idx, ip + 1);
}
insert(idx, target);
nextToUpdate = target;
```

This is the counterpart of the `ip1` and complementary insertions found in the double-fast loop: a
position the matcher walked over stays findable, but only up to a bounded count.

## Search

```c
headGrouped = (*tagRow & rowMask) * groupWidth;
matches     = ZSTD_row_getMatchMask(tagRow, tag, headGrouped, rowEntries);
for (; matches > 0 && nbAttempts > 0; matches &= matches - 1) {
    matchPos   = ((headGrouped + ZSTD_VecMask_next(matches)) / groupWidth) & rowMask;
    matchIndex = row[matchPos];
    if (matchPos == 0) continue;
    if (matchIndex < lowLimit) break;
    matchBuffer[numMatches++] = matchIndex;
    --nbAttempts;
}
/* then: insert the current byte immediately and bump nextToUpdate */
```

`ZSTD_row_getMatchMask` returns a 64-bit mask with one bit per **byte** of the tag row, rotated right
by `headGrouped` so that iteration starts at the cursor and walks towards older entries; the
`& 0x8888...` / `& 0x5555...` factor selects the lowest bit of each group according to `groupWidth`.
A portable implementation can build the mask byte by byte, position `p` (1..rowMask) contributing bit
`((p * groupWidth - headGrouped) mod 64)`; the ordering is what matters, not the vectorisation.

Matches are then tried longest-first as in the chain path, and the same `nbAttempts` budget applies
(`1 << searchLog`).

## What this means for the port

Two things in the current code have no counterpart and must not be carried over:

- `chain_depth` and the chain table: the row finder has no chain, and `searchLog` sizes the row
  instead (`rowLog`), while `hashLog` shrinks by `rowLog` to pay for the tag bits.
- The unregistered-skipped-bytes divergence: the row finder registers bounded windows of them, so
  the comment in `match_generator.rs` about positions being dropped deliberately describes the old
  path only.

### The obstacle that decides the shape of the change

The insertion lifecycle is not the one this crate has, and this is not a detail - it is the reason
the port cannot be "swap the search function and keep the loop".

Here the matcher inserts from the sequence store: a match is stored, `store_match` calls
`add_suffixes_till`, and the cursor advances. The search itself is pure - `hash_candidate_at` takes
`&self` and writes nothing.

In the reference the search *is* the insertion. `ZSTD_row_update_internal` runs at the top of every
search and brings `nextToUpdate` up to `ip`, registering everything in between, and then the search
appends the current position itself before scanning. There is no separate insertion step driven by
the sequence store; positions enter the table because the search walked past them.

Carrying this over therefore means giving the row finder its own `next_to_update` cursor, letting
the search advance and insert, and stopping `store_match` from inserting into the same structure -
otherwise positions are written twice and the "96 at the start, 32 at the end" rule has no meaning.
For the hash and tree paths that is a no-op; for the row path it replaces the ordering entirely.

Getting this wrong does not produce a compile error or a crash. It produces a stream that differs
in a way that looks like a comparison-logic bug, which is what the first three hypotheses on the
double-fast loop looked like before the write trace named the real cause.

The salt is the piece that makes a naive port fail silently: without it the rows are filled
differently and no amount of comparison-logic fixing brings the streams together.
