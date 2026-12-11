# The streaming return contract (ZSTD-5.4)

`ZSTD_compressStream2`'s return value is documented in `zstd.h` as "a minimum amount of data
remaining to be flushed from internal buffers". That sentence does not say whether source buffered
against a future block counts. The single-threaded implementation answers the question the docs
leave open:

```c
FORWARD_IF_ERROR( ZSTD_compressStream_generic(cctx, output, input, endOp), "");
return cctx->outBuffContentSize - cctx->outBuffFlushedSize; /* remaining to flush */
```

The return is exactly the **unflushed output buffer**. Source sitting in `inBuff` waiting for a full
block is not in it, and neither is the frame header, which the reference holds until the first block
exists. That is why a 10 000-byte `ZSTD_e_continue` returns 0 with a 65 536-byte output slice, and
why the reference's own "call again while the return is non-zero" loop does not spin there.

`scripts/reference/streamreturn.c` makes that visible one call at a time. It takes a script of
`c:<n>` / `f:<n>` / `e:<n>` steps, issues exactly those calls (no hidden retry), and prints the
directive, `input.pos`, `output.pos`, and the return for each:

```
streamreturn <level> <in> <out> <outcap> <script>
```

The port's counterpart is `CompressStream::compress_chunk`: one script step is one call. The test
`encoding::stream::tests::stream_return_values_match_the_reference` runs both sides over the
profiles below and asserts `reference ret == our remaining` on every step.

## Measured profiles

Reference: zstd 1.6.0, single-threaded, checksum on, source size not pledged, level 1. Source is
300 000 bytes of repetitive fixture text, except the first profile (10 003 bytes). `outcap` is the
output slice size; each call starts with `output.pos = 0`.

| profile | steps | reference return / our `remaining` |
| --- | --- | --- |
| short continue, empty continue, end, new frame (10 003 B, cap 65 536) | `c:10000 c:0 e:0 c:3 e:0` | `0 0 0 0 0` / same |
| six 50 000-byte continues, end (cap 65 536) | `c:50000 ×6 e:0` | `0 0 0 0 0 0 0` / same |
| six 50 000-byte flushes, end (cap 65 536) | `f:50000 ×6 e:0` | `0 0 0 0 0 0 0` / same |
| six continues then a flush, end (cap 65 536) | `c:50000 ×6 f:0 e:0` | `0 0 0 0 0 0 0 0` / same |
| continues under 7-byte output pressure | `c:50000 ×6 e:0` | `0 0 176 169 162 155 148` / same |
| whole-block continues, end (cap 65 536) | `c:131072 c:131072 c:37856 e:0` | `0 0 0 0` / same |

The pressure profile is the informative one. Reference and port agree byte for byte on what is
owed:

| step | directive | reference `ret` | our `remaining` | reference `in.pos` | our `read` |
| --- | --- | --- | --- | --- | --- |
| 0 | continue 50 000 | 0 | 0 | 50 000 | 50 000 |
| 1 | continue 50 000 | 0 | 0 | 50 000 | 50 000 |
| 2 | continue 50 000 | 176 | 176 | 31 072 | 50 000 |
| 3 | continue 50 000 | 169 | 169 | 0 | 50 000 |
| 4 | continue 50 000 | 162 | 162 | 0 | 50 000 |
| 5 | continue 50 000 | 155 | 155 | 0 | 50 000 |
| 6 | end | 148 | 148 | 0 | 0 |

## Divergences, named

1. **Input consumption differs.** The reference stops consuming at its internal buffer target while
   output is pending (step 2: 31 072 of 50 000) and consumes nothing while the previous output is
   still draining (steps 3–5). This port always accepts the whole input slice (`read == input.len()`)
   and keeps the rest in its own source buffer. The *return* still matches because buffered source
   is excluded from `remaining` on `Continue`; it reappears only through `Flush`/`End`, which is
   where the reference would ask for the input again. This is also why the header comments in the
   module say "input is taken whole" while the reference's `input.pos` may be short. The one place
   this port also reports `read == 0` is a call that only drains a closed frame's tail: `End` or
   `Flush` there ignores its input, exactly as the reference does, and the input has to be fed
   again after `remaining` reaches 0.

2. **`Continue` after `End` with a buffered tail.** `zstd.h` says only `ZSTD_e_end` and
   `ZSTD_e_flush` are allowed while the return is non-zero. The reference does not enforce it: the
   next `Continue` silently ignores its input, drains one output slice, and returns the remaining
   output (measured: with cap 1, `End` returns 278, then `Continue` with 3 bytes reports `in.pos 0`
   and returns 277). This port refuses it with `EncodingError::InvalidDirective` and the message
   `Continue after End while the frame's tail is still buffered; call End or Flush until remaining
   == 0`. Silently dropping caller bytes is worse than a state error, and the header already makes
   the restriction part of the caller contract. `End` and `Flush` still drain the tail. Once the
   tail is out (`remaining == 0`), `Continue` starts a new frame normally.

3. **Header timing was ours, and is now fixed.** Before this task the port copied the frame header
   into the caller's slice as soon as it began a frame; the reference holds it until the first block
   and reports 0 for a short `Continue`. The trace caught it because the pressure profile's pending
   count differed by exactly the six header bytes (176 against 170). The port now drains only queued
   block output before encoding and copies the header together with the first block, as the
   reference does. Frame bytes were already identical; only the per-call split moved.

4. **When output is queued, `remaining` is exactly that queue.** Once the queue is empty but
   `Flush`/`End` still has accepted source to encode, `remaining` reports the buffered source size,
   which can be larger than the compressed bytes it will become. The reference would still have
   that input outside (`input.pos` short) with a return of 0; reporting 0 here would be unsafe
   because this port has already taken the input. The conservative non-zero value is what keeps the
   documented `End` loop from stopping before the frame is complete.

## Decision on `remaining`

`remaining` was changed to the owed-now semantics rather than renamed.

* On `Continue` it is the queued compressed output only. Buffered source and the held header do not
  count. This makes the reference's standard `while returning != 0` pattern safe: it stops instead
  of spinning.
* On `Flush`/`End` it is the queued output while there is any; when the queue empties it falls back
  to the accepted source (and, for an unfinished `End`, at least 1 for the epilogue). Zero means the
  directive is complete.

Renaming alone would have kept a field whose obvious use - loop while non-zero - hangs on any short
`Continue`, which is the trap this task started from. The in-tree consumers only loop on it for
`End`, where the new value is still non-zero until the frame is closed; the tests and the large
dictionary harness were checked. The docstrings of `StreamProgress` and `CompressStream` state the
new meaning, the state diagram, the post-`End` rule, and the terminating caller loop.

## Progress guarantee and the forbidden states

* Empty `Continue` with a non-empty but incomplete block is a no-op: it returns `read = written = 0`,
  `remaining = 0`, and does no work. It is not an error and it cannot spin. An empty `Continue`
  after the frame is closed (`remaining == 0`) starts a new frame, exactly like the reference's
  session reset.
* Empty output is refused before any state change: `compress_chunk` returns `WouldBlock` and the
  caller must provide room. Zero capacity therefore cannot create an infinite retry loop.
* `Continue` while a closed frame's tail is buffered is `InvalidDirective`; `End` and `Flush` drain
  the tail. A test drives this to `remaining == 0` to prove `End` still works after the refusal.
* The documented loop is the one in the `stream` module docs: feed with `Continue` and drain only
  while `written == output.len()`, then call `End` until `remaining == 0`. A test runs it for
  `{10 000, 300 000}` source bytes × `{1, 65 536}` output bytes, caps the total call count at
  100 000, and compares the resulting frame with the reference's `streamseq`; all four are
  byte-equal.

## Tests

| test | what it pins |
| --- | --- |
| `stream_return_values_match_the_reference` | the six profiles above; prints the reference/our table under `--nocapture` |
| `continue_after_end_with_a_buffered_tail_is_refused` | `InvalidDirective` message by literal, and that `End` still drains afterwards |
| `continue_after_a_complete_end_starts_a_new_frame` | two concatenated frames decode with the reference `zstd -d` to source + `XYZ` |
| `the_documented_loop_terminates_for_all_buffer_sizes` | four input/output size combinations, bounded call count, frame equal to `streamseq` |
| `empty_input_and_zero_output_do_not_hang` | a five-second watchdog around empty input/zero output; empty `Continue` reports nothing owed |
| `stream_directive_profiles_match_the_reference` | the earlier directive/chunk profiles still match, now with a hard failure when the oracle is absent |

`streamseq_oracle` and `streamreturn_oracle` no longer return `Option`: a missing reference panics
with the path it searched, so a green run cannot mean "no comparison was made".
