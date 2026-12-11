# Running the suite in release

`scripts/tests.sh` runs the dev profile. That is the gate, and it stays the gate. This file is
about the second profile: what broke when the suite was built with `--release`, what was done
about it, what the release run costs against dev, and how to ask for it.

## The defect

`cargo test --release --features cli,lzma,lz4,zlib` did not compile:

```
error[E0599]: no method named `debug_check_match` found for struct `match_generator::MatchGenerator`
  --> ruzstd/src/encoding/match_generator.rs:10280:22
error: could not compile `ruzstd` (lib test) due to 7 previous errors
```

Seven call sites in `mod match_verification` and `mod window_eviction` use
`MatchGenerator::debug_check_match`, which was `#[cfg(debug_assertions)]`. In the release test
build `debug_assertions` is off, so the method did not exist. Nothing caught this because
`scripts/tests.sh` only ever asked for the dev profile; the release test run had not been
attempted since the helper was introduced.

## The fix: `cfg(any(debug_assertions, test))`

The helper, the fields and call sites it needs (`concat_window` and its maintenance in
`add_data`/`evict`), and its two encoder call sites are now gated on
`#[cfg(any(debug_assertions, test))]`. The body uses `assert_eq!` rather than `debug_assert_eq!`:
the latter compiles to nothing without `debug_assertions`, so in the release test build the check
would have been present but silent and the three `should_panic` tests would have passed for the
wrong reason. The function exists only under that `cfg`, so the assertion is in no shipping build.

The alternative — `#[cfg(debug_assertions)]` on the tests — was rejected because those tests do
not verify a debug-only property of the *data*; they verify the helper's arithmetic (its guard,
its subtraction, its slice bounds) and would have been dropped from the release suite entirely.
The gate that follows from that choice is real, and it is measured, not assumed:

* mutating the guard `<` to `<=` in `debug_check_match` makes
  `a_match_at_the_exact_window_boundary_is_still_checked` fail **in the release profile**;
* mutating the start index `len - unprocessed - offset` to `... - offset + 1` makes 16 of the 151
  `encoding::` tests fail in the release profile, 14 of them with the encoder's own
  `"match at offset … does not describe the data"` panic (frame-compressor, bt-tree, fast- and
  lazy-strategy tests).

So the release run does not merely compile in release: the matcher's window-consistency check is
executed by the encoder inside it.

One limit is worth stating. `cfg(test)` is set only for the crate's own unit-test build;
integration tests (`ruzstd/tests/*.rs`) link a lib compiled without it, so they run without the
check, exactly like a production release binary. The check is a debug invariant of the encoder,
not a property of the release build; what changed is that the release *unit* run no longer hides
it.

## Numbers

Same machine, same reference mounts, warm target directory, `scripts/tests.sh` in both profiles.
"Test time" is the sum of the `finished in` of all 17 test binaries; "wall" includes cargo's
up-to-date check and the container.

| binary | dev passed | dev s | release passed | release s |
|---|---:|---:|---:|---:|
| subcommands `src/main.rs` | 59 | 0.27 | 59 | 0.05 |
| `ruzstd` lib | 338 | 10.22 | 337 | 0.79 |
| `ruzstd` `src/cli/main.rs` | 43 | 1.39 | 43 | 0.27 |
| `tests/cli.rs` | 57 | 2.21 | 57 | 0.34 |
| `tests/large_dictionary.rs` | 2 | 16.75 | 2 | 2.55 |
| `tests/mt_layout.rs` | 3 | 14.19 | 3 | 1.88 |
| other 10 binaries | 64 | 0.82 | 64 | 0.13 |
| Doc-tests `ruzstd` | 10 | 0.14 | 10 | 2.29 |
| **total** | **576** | **45.99** | **575** | **8.30** |

Wall: **50 s dev against 9 s release**. The release test build itself is the one-off: the first
run after a source change took 57 s, a warm rerun 9 s, and the plain
`cargo test --release --features cli,lzma,lz4,zlib` 10 s. Doc-tests are the one place release is
slower (2.29 s against 0.14 s): each doctest links a separate `lto = "fat"` binary.

The 575 against 576 is not a lost test. The one difference is
`bit_io::bit_writer::tests::catches_dirty_upper_bits`, already gated on `#[cfg(debug_assertions)]`
before this change because it asserts a `debug_assert!` that the release build removes; its own
comment says so. The four `match_verification` tests that used to break the build now run in
release, and so do the encoder tests that call the check.

No test fails in release.

## How to run it

```
sh scripts/build.sh test-release                  # cargo test --release, same features
RRL_TEST_PROFILE=release sh scripts/tests.sh      # the same suite and reference gate
```

`scripts/tests.sh` keeps dev as its default: the gate's numbers (576 passed, 0 failed, 7 in
`mt_pool::tests`, 12 reference comparisons) are unchanged, and an unknown `RRL_TEST_PROFILE` is
an error rather than a silent fallback. `build.sh test-release` shares `target-cli` with the
dev modes; cargo keeps `debug/` and `release/` apart, so switching profiles evicts nothing.
