# Corpus for compression measurements

Every number in this project is measured on these files. They are generated, not captured, and
the generator is deterministic: the same seed produces the same bytes, so a size that moves
between runs moved because of the codec.

```sh
cargo run -p xtask -- gen-corpus      # (re)write the files below
cargo run -p xtask -- compare         # raw / C zstd / ours, per file
```

Both commands run in the pinned toolchain image `rust:1.99.1-bullseye`, which is built from
`docker/toolchain.Dockerfile` in this repository: Rust 1.99.1 on Debian 11 (bullseye, glibc 2.31)
plus the `zstd` CLI that the reference column needs and the profiling tools. The tag is not
upstream's - official bullseye images stop at 1.90 - so `scripts/image.sh` builds it on demand.

The files are committed on purpose. A corpus that can silently change underneath the numbers is
not a corpus: regenerating it must show up as a diff in review.

## Security descriptors

Real `SECURITY_DESCRIPTOR_RELATIVE` bytes — a header, an owner, a group and a DACL of ACEs — built
by `xtask/src/sd.rs`. The sizes therefore come out of the format rather than out of a guess.

| file | what it represents |
|---|---|
| `acl-default-gpo.bin` | a default GPO descriptor: SYSTEM and the admin groups full control, Authenticated Users read and apply. 4 ACE |
| `acl-delegated-012.bin` | delegation to a dozen groups, mixed masks, inheritance flags |
| `acl-delegated-020.bin` | the same at 20 ACE |
| `acl-delegated-050.bin` | the same at 50 ACE |
| `acl-single-domain-111.bin` | 111 ACE in one domain — the largest descriptor that fits an ext4 xattr value unsqueezed (4040 bytes) |
| `acl-single-domain-1818.bin` | 1818 ACE, the ceiling of the format itself: the DACL size field is 16-bit, and 1818 × 36 bytes fills it |
| `acl-foreign-domains-111.bin` | every ACE from a different domain — the case where SID prefix reuse gives nothing and only the header structure can be compressed |

The principals and their roles in the default GPO descriptor are the documented defaults. The
masks are the standard `FILE_*` combinations Windows shows as "Full control", "Modify", "Read &
execute" and "Read"; they are not a capture from a live domain, and this file does not claim to
be one.

## Text that actually lives in SYSVOL

| file | what it represents |
|---|---|
| `gpo-gpttmpl.inf` | a `secedit` security template: password policy, audit policy, registry values, 22 privilege rights and group membership, in the exact INI shape a GPO stores |
| `netlogon-logon.bat` | a logon script mapping shares and printers |
| `netlogon-map.vbs` | drive mapping in VBScript |
| `netlogon-setup.ps1` | a startup script writing registry values and restarting services |

These are written to be authentic in shape and content, but they are not copies of anyone's
production scripts.

## Deliberate worst cases

| file | why |
|---|---|
| `random-001k.bin` | incompressible input at a realistic small size |
| `random-016k.bin` | the same at 16 KiB |
| `periodic-016k.bin` | one 41-byte period repeated: every sequence has the same literal length, match length and offset code |

The random files exist to catch the missing "store the block raw when compression loses" path. A
codec that cannot be beaten by noise is a codec that never compares its output with its input.

`periodic-016k.bin` exists for the opposite reason: it is the only input where the RLE table mode
is reachable. A real descriptor makes the codes merely *nearly* constant - 1809 of 1823 match
lengths agree - so the RLE branch would be dead code without this file, and dead code in a
bitstream writer fails only when someone finally reaches it.

## Reading the table

```
file                                    raw        C     ours      diff   ours, µs
acl-single-domain-111.bin              4068      241      431    -78.8%        472
```

`diff` is ours against C at the same level: **positive means we are smaller**, negative means we
lost. The `ours, µs` column is the best of five runs on one input — enough to notice that a
change made compression ten times slower, not enough to publish as a benchmark.

## Baseline before any work on the encoder

`ruzstd` 0.9.2 as forked, `CompressionLevel::Fastest`, reference `zstd` CLI v1.4.8:

```
file                                    raw        C     ours      diff   ours, µs
acl-default-gpo.bin                     172      101      129    -27.7%        173
acl-delegated-012.bin                   392      163      207    -27.0%        200
acl-delegated-020.bin                   624      201      264    -31.3%        258
acl-delegated-050.bin                  1508      339      435    -28.3%        289
acl-foreign-domains-111.bin            4068     1662     1829    -10.0%        910
acl-single-domain-111.bin              4068      241      433    -79.7%        454
acl-single-domain-1818.bin            65520     2192     6576   -200.0%       2583
gpo-gpttmpl.inf                        2497      955     1209    -26.6%        320
netlogon-logon.bat                      678      301      377    -25.2%        232
netlogon-map.vbs                        706      390      486    -24.6%        284
netlogon-setup.ps1                      840      524      650    -24.0%        322
random-001k.bin                        1024     1037     1033      0.4%        168
random-016k.bin                       16384    16397    16393      0.0%       2415
TOTAL                                 98481    24503    30021    -22.5%
```

What the baseline says:

- structured descriptors are where the gap lives: −79.7 % at 111 ACE and −200 % at 1818 ACE,
  against −27 % on text and −10 % on foreign domains;
- text is a steady quarter worse, which is what missing repeat offsets look like;
- random data matches the reference, because both mostly store it.

Every stage below is measured against this table, not against a feeling.

