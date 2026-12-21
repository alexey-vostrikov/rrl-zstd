use super::super::blocks::sequence_section::ModeType;
use super::super::blocks::sequence_section::Sequence;
use super::super::blocks::sequence_section::SequencesHeader;
use super::scratch::FSEScratch;
use crate::bit_io::BitReaderReversed;
use crate::blocks::sequence_section::{
    MAX_LITERAL_LENGTH_CODE, MAX_MATCH_LENGTH_CODE, MAX_OFFSET_CODE,
};
use crate::decoding::errors::DecodeSequenceError;
use crate::fse::FSEDecoder;
use alloc::vec::Vec;

/// Decode the provided source as a series of sequences into the supplied `target`.
pub fn decode_sequences(
    section: &SequencesHeader,
    source: &[u8],
    scratch: &mut FSEScratch,
    target: &mut Vec<Sequence>,
) -> Result<(), DecodeSequenceError> {
    let bytes_read = maybe_update_fse_tables(section, source, scratch)?;

    vprintln!("Updating tables used {} bytes", bytes_read);

    let bit_stream = &source[bytes_read..];

    let mut br = BitReaderReversed::new(bit_stream);

    //skip the 0 padding at the end of the last byte of the bit stream and throw away the first 1 found
    let mut skipped_bits = 0;
    loop {
        let val = br.get_bits(1);
        skipped_bits += 1;
        if val == 1 || skipped_bits > 8 {
            break;
        }
    }
    if skipped_bits > 8 {
        //if more than 7 bits are 0, this is not the correct end of the bitstream. Either a bug or corrupted data
        return Err(DecodeSequenceError::ExtraPadding { skipped_bits });
    }

    if scratch.ll_rle.is_some() || scratch.ml_rle.is_some() || scratch.of_rle.is_some() {
        decode_sequences_with_rle(section, &mut br, scratch, target)
    } else {
        decode_sequences_without_rle(section, &mut br, scratch, target)
    }
}

fn decode_sequences_with_rle(
    section: &SequencesHeader,
    br: &mut BitReaderReversed<'_>,
    scratch: &FSEScratch,
    target: &mut Vec<Sequence>,
) -> Result<(), DecodeSequenceError> {
    let mut ll_dec = FSEDecoder::new(&scratch.literal_lengths);
    let mut ml_dec = FSEDecoder::new(&scratch.match_lengths);
    let mut of_dec = FSEDecoder::new(&scratch.offsets);

    if scratch.ll_rle.is_none() {
        ll_dec.init_state(br)?;
    }
    if scratch.of_rle.is_none() {
        of_dec.init_state(br)?;
    }
    if scratch.ml_rle.is_none() {
        ml_dec.init_state(br)?;
    }

    target.clear();
    target.reserve(section.num_sequences as usize);

    for _seq_idx in 0..section.num_sequences {
        //get the codes from either the RLE byte or from the decoder
        let ll_code = if let Some(ll_rle) = scratch.ll_rle {
            ll_rle
        } else {
            ll_dec.decode_symbol()
        };
        let ml_code = if let Some(ml_rle) = scratch.ml_rle {
            ml_rle
        } else {
            ml_dec.decode_symbol()
        };
        let of_code = if let Some(of_rle) = scratch.of_rle {
            of_rle
        } else {
            of_dec.decode_symbol()
        };

        let (ll_value, ll_num_bits) = lookup_ll_code(ll_code);
        let (ml_value, ml_num_bits) = lookup_ml_code(ml_code);

        //println!("Sequence: {}", i);
        //println!("of stat: {}", of_dec.state);
        //println!("of Code: {}", of_code);
        //println!("ll stat: {}", ll_dec.state);
        //println!("ll bits: {}", ll_num_bits);
        //println!("ll Code: {}", ll_value);
        //println!("ml stat: {}", ml_dec.state);
        //println!("ml bits: {}", ml_num_bits);
        //println!("ml Code: {}", ml_value);
        //println!("");

        if of_code > MAX_OFFSET_CODE {
            return Err(DecodeSequenceError::UnsupportedOffset {
                offset_code: of_code,
            });
        }

        let (obits, ml_add, ll_add) = br.get_bits_triple(of_code, ml_num_bits, ll_num_bits);
        let offset = obits as u32 + (1u32 << of_code);

        if offset == 0 {
            return Err(DecodeSequenceError::ZeroOffset);
        }

        target.push(Sequence {
            ll: ll_value + ll_add as u32,
            ml: ml_value + ml_add as u32,
            of: offset,
        });

        if target.len() < section.num_sequences as usize {
            //println!(
            //    "Bits left: {} ({} bytes)",
            //    br.bits_remaining(),
            //    br.bits_remaining() / 8,
            //);
            if scratch.ll_rle.is_none() {
                ll_dec.update_state(br);
            }
            if scratch.ml_rle.is_none() {
                ml_dec.update_state(br);
            }
            if scratch.of_rle.is_none() {
                of_dec.update_state(br);
            }
        }

        if br.bits_remaining() < 0 {
            return Err(DecodeSequenceError::NotEnoughBytesForNumSequences);
        }
    }

    if br.bits_remaining() > 0 {
        Err(DecodeSequenceError::ExtraBits {
            bits_remaining: br.bits_remaining(),
        })
    } else {
        Ok(())
    }
}

fn decode_sequences_without_rle(
    section: &SequencesHeader,
    br: &mut BitReaderReversed<'_>,
    scratch: &FSEScratch,
    target: &mut Vec<Sequence>,
) -> Result<(), DecodeSequenceError> {
    let mut ll_dec = FSEDecoder::new(&scratch.literal_lengths);
    let mut ml_dec = FSEDecoder::new(&scratch.match_lengths);
    let mut of_dec = FSEDecoder::new(&scratch.offsets);

    ll_dec.init_state(br)?;
    of_dec.init_state(br)?;
    ml_dec.init_state(br)?;

    target.clear();
    target.reserve(section.num_sequences as usize);

    let mut seq_idx = 0;
    const UNROLL: u32 = 4;

    // For each of the sequences we read a triple to update the fse states and one triple to decode the three parts of the sequence.
    // The first read is bound by the tables maximum accuracy_log, which is 9 for literal and match length and 8 for offsets.
    // The second read is bound by the additional bits literal/match length may need and the maximum supported offset.
    // To be able to use refill_unchecked we need to make sure we have at least this amount left in the stream
    //
    // This means we would need to keep about 20 bytes in the stream to satisfy the maximum requirement
    // Benchmarking shows that just checking against 32 is much cheaper and processing a few more sequences with the slower
    // checked code is worth it
    let max_bits_read_per_update = scratch.literal_lengths.accuracy_log
        + scratch.match_lengths.accuracy_log
        + scratch.offsets.accuracy_log;
    let max_bits_read_per_triple = 16 + 16 + MAX_OFFSET_CODE;
    let max_bits_read_per_loop =
        max_bits_read_per_triple as u32 + max_bits_read_per_update as u32 * UNROLL;
    let max_bytes_read_per_loop = max_bits_read_per_loop.div_ceil(8);
    debug_assert!(max_bytes_read_per_loop <= 32);
    const MAX_BYTES_READ_PER_LOOP: usize = 32;

    if section.num_sequences > UNROLL {
        while seq_idx < section.num_sequences - UNROLL && br.byte_idx() > MAX_BYTES_READ_PER_LOOP {
            br.refill_unchecked();
            let sequence1 = decode_sequence_without_rle(br, &mut ll_dec, &mut ml_dec, &mut of_dec)?;
            FSEDecoder::update_state_triple::<true>(&mut ll_dec, &mut ml_dec, &mut of_dec, br);

            br.refill_unchecked();
            let sequence2 = decode_sequence_without_rle(br, &mut ll_dec, &mut ml_dec, &mut of_dec)?;
            FSEDecoder::update_state_triple::<true>(&mut ll_dec, &mut ml_dec, &mut of_dec, br);

            br.refill_unchecked();
            let sequence3 = decode_sequence_without_rle(br, &mut ll_dec, &mut ml_dec, &mut of_dec)?;
            FSEDecoder::update_state_triple::<true>(&mut ll_dec, &mut ml_dec, &mut of_dec, br);

            br.refill_unchecked();
            let sequence4 = decode_sequence_without_rle(br, &mut ll_dec, &mut ml_dec, &mut of_dec)?;
            FSEDecoder::update_state_triple::<true>(&mut ll_dec, &mut ml_dec, &mut of_dec, br);

            target.push(sequence1);
            target.push(sequence2);
            target.push(sequence3);
            target.push(sequence4);

            seq_idx += UNROLL;
        }
    }

    while seq_idx < section.num_sequences {
        br.refill();
        let sequence = decode_sequence_without_rle(br, &mut ll_dec, &mut ml_dec, &mut of_dec)?;
        if seq_idx < section.num_sequences - 1 {
            FSEDecoder::update_state_triple::<false>(&mut ll_dec, &mut ml_dec, &mut of_dec, br);
        }

        target.push(sequence);

        if br.bits_remaining() < 0 {
            return Err(DecodeSequenceError::NotEnoughBytesForNumSequences);
        }
        seq_idx += 1;
    }

    if br.bits_remaining() > 0 {
        Err(DecodeSequenceError::ExtraBits {
            bits_remaining: br.bits_remaining(),
        })
    } else {
        Ok(())
    }
}

#[inline(always)]
/// Assumes the bitreader has been refilled before calling this
fn decode_sequence_without_rle(
    br: &mut BitReaderReversed<'_>,
    ll_dec: &mut FSEDecoder<'_>,
    ml_dec: &mut FSEDecoder<'_>,
    of_dec: &mut FSEDecoder<'_>,
) -> Result<Sequence, DecodeSequenceError> {
    let ll_code = ll_dec.decode_symbol();
    let ml_code = ml_dec.decode_symbol();
    let of_code = of_dec.decode_symbol();

    let (ll_value, ll_num_bits) = lookup_ll_code(ll_code);
    let (ml_value, ml_num_bits) = lookup_ml_code(ml_code);

    if of_code > MAX_OFFSET_CODE {
        return Err(DecodeSequenceError::UnsupportedOffset {
            offset_code: of_code,
        });
    }

    let (obits, ml_add, ll_add) = br.get_bits_triple_unchecked(of_code, ml_num_bits, ll_num_bits);
    let offset = obits as u32 + (1u32 << of_code);

    if offset == 0 {
        return Err(DecodeSequenceError::ZeroOffset);
    }

    Ok(Sequence {
        ll: ll_value + ll_add as u32,
        ml: ml_value + ml_add as u32,
        of: offset,
    })
}

/// Look up the provided state value from a literal length table predefined
/// by the Zstandard reference document. Returns a tuple of (value, number of bits).
///
/// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#appendix-a---decoding-tables-for-predefined-codes>
fn lookup_ll_code(code: u8) -> (u32, u8) {
    match code {
        0..=15 => (u32::from(code), 0),
        16 => (16, 1),
        17 => (18, 1),
        18 => (20, 1),
        19 => (22, 1),
        20 => (24, 2),
        21 => (28, 2),
        22 => (32, 3),
        23 => (40, 3),
        24 => (48, 4),
        25 => (64, 6),
        26 => (128, 7),
        27 => (256, 8),
        28 => (512, 9),
        29 => (1024, 10),
        30 => (2048, 11),
        31 => (4096, 12),
        32 => (8192, 13),
        33 => (16384, 14),
        34 => (32768, 15),
        35 => (65536, 16),
        _ => unreachable!("Illegal literal length code was: {}", code),
    }
}

/// Look up the provided state value from a match length table predefined
/// by the Zstandard reference document. Returns a tuple of (value, number of bits).
///
/// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#appendix-a---decoding-tables-for-predefined-codes>
fn lookup_ml_code(code: u8) -> (u32, u8) {
    match code {
        0..=31 => (u32::from(code) + 3, 0),
        32 => (35, 1),
        33 => (37, 1),
        34 => (39, 1),
        35 => (41, 1),
        36 => (43, 2),
        37 => (47, 2),
        38 => (51, 3),
        39 => (59, 3),
        40 => (67, 4),
        41 => (83, 4),
        42 => (99, 5),
        43 => (131, 7),
        44 => (259, 8),
        45 => (515, 9),
        46 => (1027, 10),
        47 => (2051, 11),
        48 => (4099, 12),
        49 => (8195, 13),
        50 => (16387, 14),
        51 => (32771, 15),
        52 => (65539, 16),
        _ => unreachable!("Illegal match length code was: {}", code),
    }
}

// This info is buried in the symbol compression mode table
/// "The maximum allowed accuracy log for literals length and match length tables is 9"
pub const LL_MAX_LOG: u8 = 9;
/// "The maximum allowed accuracy log for literals length and match length tables is 9"
pub const ML_MAX_LOG: u8 = 9;
/// "The maximum accuracy log for the offset table is 8."
pub const OF_MAX_LOG: u8 = 8;

fn maybe_update_fse_tables(
    section: &SequencesHeader,
    source: &[u8],
    scratch: &mut FSEScratch,
) -> Result<usize, DecodeSequenceError> {
    let modes = section
        .modes
        .ok_or(DecodeSequenceError::MissingCompressionMode)?;

    let mut bytes_read = 0;

    match modes.ll_mode() {
        ModeType::FSECompressed => {
            let bytes = scratch.literal_lengths.build_decoder(source, LL_MAX_LOG)?;
            bytes_read += bytes;

            vprintln!("Updating ll table");
            vprintln!("Used bytes: {}", bytes);
            scratch.ll_rle = None;
        }
        ModeType::RLE => {
            vprintln!("Use RLE ll table");
            if source.is_empty() {
                return Err(DecodeSequenceError::MissingByteForRleLlTable);
            }
            bytes_read += 1;
            if source[0] > MAX_LITERAL_LENGTH_CODE {
                return Err(DecodeSequenceError::MissingByteForRleMlTable);
            }
            scratch.ll_rle = Some(source[0]);
        }
        ModeType::Predefined => {
            vprintln!("Use predefined ll table");
            scratch.literal_lengths.build_from_probabilities(
                LL_DEFAULT_ACC_LOG,
                &Vec::from(&LITERALS_LENGTH_DEFAULT_DISTRIBUTION[..]),
            )?;
            scratch.ll_rle = None;
        }
        ModeType::Repeat => {
            vprintln!("Repeat ll table");
            /* Nothing to do */
        }
    };

    let of_source = &source[bytes_read..];

    match modes.of_mode() {
        ModeType::FSECompressed => {
            let bytes = scratch.offsets.build_decoder(of_source, OF_MAX_LOG)?;
            vprintln!("Updating of table");
            vprintln!("Used bytes: {}", bytes);
            bytes_read += bytes;
            scratch.of_rle = None;
        }
        ModeType::RLE => {
            vprintln!("Use RLE of table");
            if of_source.is_empty() {
                return Err(DecodeSequenceError::MissingByteForRleOfTable);
            }
            bytes_read += 1;
            if of_source[0] > MAX_OFFSET_CODE {
                return Err(DecodeSequenceError::MissingByteForRleMlTable);
            }
            scratch.of_rle = Some(of_source[0]);
        }
        ModeType::Predefined => {
            vprintln!("Use predefined of table");
            scratch.offsets.build_from_probabilities(
                OF_DEFAULT_ACC_LOG,
                &Vec::from(&OFFSET_DEFAULT_DISTRIBUTION[..]),
            )?;
            scratch.of_rle = None;
        }
        ModeType::Repeat => {
            vprintln!("Repeat of table");
            /* Nothing to do */
        }
    };

    let ml_source = &source[bytes_read..];

    match modes.ml_mode() {
        ModeType::FSECompressed => {
            let bytes = scratch.match_lengths.build_decoder(ml_source, ML_MAX_LOG)?;
            bytes_read += bytes;
            vprintln!("Updating ml table");
            vprintln!("Used bytes: {}", bytes);
            scratch.ml_rle = None;
        }
        ModeType::RLE => {
            vprintln!("Use RLE ml table");
            if ml_source.is_empty() {
                return Err(DecodeSequenceError::MissingByteForRleMlTable);
            }
            bytes_read += 1;
            if ml_source[0] > MAX_MATCH_LENGTH_CODE {
                return Err(DecodeSequenceError::MissingByteForRleMlTable);
            }
            scratch.ml_rle = Some(ml_source[0]);
        }
        ModeType::Predefined => {
            vprintln!("Use predefined ml table");
            scratch.match_lengths.build_from_probabilities(
                ML_DEFAULT_ACC_LOG,
                &Vec::from(&MATCH_LENGTH_DEFAULT_DISTRIBUTION[..]),
            )?;
            scratch.ml_rle = None;
        }
        ModeType::Repeat => {
            vprintln!("Repeat ml table");
            /* Nothing to do */
        }
    };

    Ok(bytes_read)
}

// The default Literal Length decoding table uses an accuracy logarithm of 6 bits.
const LL_DEFAULT_ACC_LOG: u8 = 6;
/// If [ModeType::Predefined] is selected for a symbol type, its FSE decoding
/// table is generated using a predefined distribution table.
///
/// https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#literals-length
const LITERALS_LENGTH_DEFAULT_DISTRIBUTION: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];

// The default Match Length decoding table uses an accuracy logarithm of 6 bits.
const ML_DEFAULT_ACC_LOG: u8 = 6;
/// If [ModeType::Predefined] is selected for a symbol type, its FSE decoding
/// table is generated using a predefined distribution table.
///
/// https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#match-length
const MATCH_LENGTH_DEFAULT_DISTRIBUTION: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];

// The default Match Length decoding table uses an accuracy logarithm of 5 bits.
const OF_DEFAULT_ACC_LOG: u8 = 5;
/// If [ModeType::Predefined] is selected for a symbol type, its FSE decoding
/// table is generated using a predefined distribution table.
///
/// https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#match-length
const OFFSET_DEFAULT_DISTRIBUTION: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

#[test]
fn test_ll_default() {
    let mut table = crate::fse::FSETable::new(MAX_LITERAL_LENGTH_CODE);
    table
        .build_from_probabilities(
            LL_DEFAULT_ACC_LOG,
            &Vec::from(&LITERALS_LENGTH_DEFAULT_DISTRIBUTION[..]),
        )
        .unwrap();

    #[cfg(feature = "std")]
    for idx in 0..table.decode.len() {
        std::println!(
            "{:3}: {:3} {:3} {:3}",
            idx,
            table.decode[idx].symbol,
            table.decode[idx].num_bits,
            table.decode[idx].base_line
        );
    }

    assert!(table.decode.len() == 64);

    //just test a few values. TODO test all values
    assert!(table.decode[0].symbol == 0);
    assert!(table.decode[0].num_bits == 4);
    assert!(table.decode[0].base_line == 0);

    assert!(table.decode[19].symbol == 27);
    assert!(table.decode[19].num_bits == 6);
    assert!(table.decode[19].base_line == 0);

    assert!(table.decode[39].symbol == 25);
    assert!(table.decode[39].num_bits == 4);
    assert!(table.decode[39].base_line == 16);

    assert!(table.decode[60].symbol == 35);
    assert!(table.decode[60].num_bits == 6);
    assert!(table.decode[60].base_line == 0);

    assert!(table.decode[59].symbol == 24);
    assert!(table.decode[59].num_bits == 5);
    assert!(table.decode[59].base_line == 32);
}

/// Run a test body in a worker thread and fail if it does not finish within ninety seconds.
///
/// The padding-skip loop in `decode_sequences` becomes a spin under a mutation of
/// `skipped_bits += 1`: a stream with no marker then never reaches the `> 8` exit. Without a
/// deadline the test binary hangs until cargo-mutants' timeout and the verdict is TIMEOUT instead
/// of CAUGHT. A panic in the worker is re-raised unchanged in the test thread.
#[cfg(test)]
fn with_deadline<T, F>(what: &'static str, seconds: u64, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(std::time::Duration::from_secs(seconds)) {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => std::panic::resume_unwind(payload),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            std::eprintln!("{what}: не завершилось за {seconds} с (deadline)");
            std::process::exit(101);
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{}: рабочий поток не отправил результат", what)
        }
    }
}

/// The RLE mode of the sequence tables, which our own encoder never emits.
///
/// When a table holds a single symbol the format lets the block say so in one byte instead of
/// describing a distribution, and `decode_sequences` then takes a second path
/// (`decode_sequences_with_rle`) that also skips the state updates. Nothing exercised it: the
/// encoder always chooses predefined or FSE tables - instrumented on three distinct corpora at
/// two levels, `ll_rle`/`ml_rle`/`of_rle` were `None` every time - and the 200-frame test corpus
/// has no such frame.
///
/// The source below is built by hand. Its layout is one byte per RLE table in the order the
/// decoder reads them (ll, of, ml), then the bit stream: the data bits sit in the low bits and
/// the padding marker above them, so `0x10` means "four zero bits, then the marker".
///
/// Measured vectors, not derived:
///
/// | ll \| of \| ml \| stream | sequence |
/// |---|---|---|
/// | 0 \| 0 \| 0 \| `0x01` | `(0, 3, 1)` - ml code 0 means length 3, of code 0 means offset 1 |
/// | 16 \| 3 \| 0 \| `0x10` | `(16, 3, 8)` |
/// | 16 \| 3 \| 0 \| `0x11` | `(17, 3, 8)` - the extra literal-length bit adds one |
/// | 16 \| 3 \| 0 \| `0x12` | `(16, 3, 9)` - the extra offset bit adds one to `1 << 3` |
#[test]
fn rle_sequence_tables_decode_without_state_updates() {
    with_deadline(
        "rle_sequence_tables_decode_without_state_updates",
        90,
        || {
            use crate::blocks::sequence_section::SequencesHeader;
            use crate::decoding::scratch::FSEScratch;

            // Both low bits of the modes byte are reserved, then ml, of and ll take two bits each:
            // `0b01_01_01_00` is RLE for all three tables.
            const ALL_RLE: u8 = 0b01_01_01_00;

            let decode = |num_sequences: u8, source: &[u8]| {
                let mut header = SequencesHeader::new();
                header
                    .parse_from_header(&[num_sequences, ALL_RLE])
                    .expect("заголовок последовательностей");
                let mut scratch = FSEScratch::new();
                let mut target = alloc::vec::Vec::new();
                let result = decode_sequences(&header, source, &mut scratch, &mut target);
                let sequences: alloc::vec::Vec<(u32, u32, u32)> =
                    target.iter().map(|s| (s.ll, s.ml, s.of)).collect();
                (result, sequences)
            };

            // One sequence, all codes zero: the shortest possible stream.
            let (result, sequences) = decode(1, &[0, 0, 0, 0x01]);
            assert!(
                result.is_ok(),
                "минимальный RLE-поток обязан читаться: {:?}",
                result
            );
            assert_eq!(
                alloc::vec![(0, 3, 1)],
                sequences,
                "коды 0 дают длину 3 и смещение 1"
            );

            // The same table bytes, one and two bits set: the additional bits are added, not
            // subtracted, and the offset is `extra + (1 << code)`.
            for (stream, expected) in [
                (0x10u8, (16u32, 3u32, 8u32)),
                (0x11, (17, 3, 8)),
                (0x12, (16, 3, 9)),
                (0x1C, (16, 3, 14)),
            ] {
                let (result, sequences) = decode(1, &[16, 3, 0, stream]);
                assert!(
                    result.is_ok(),
                    "поток {:02x} обязан читаться: {:?}",
                    stream,
                    result
                );
                assert_eq!(alloc::vec![expected], sequences, "поток {:02x}", stream);
            }

            // A match-length code with one extra bit, set: `ml_value + ml_add`, and this byte is one of
            // the two streams that consume exactly one data bit (`0x02` is "one zero bit, then the
            // marker"; `0x03` sets that bit).
            for (stream, expected) in [(0x02u8, (0u32, 35u32, 1u32)), (0x03, (0, 36, 1))] {
                let (result, sequences) = decode(1, &[0, 0, 32, stream]);
                assert!(
                    result.is_ok(),
                    "поток {:02x} обязан читаться: {:?}",
                    stream,
                    result
                );
                assert_eq!(alloc::vec![expected], sequences, "поток {:02x}", stream);
            }

            // Two sequences: the loop runs twice and no state is carried between them, because every
            // table is RLE. A loop bound that runs once, or one that runs three times, changes the
            // count.
            let (result, sequences) = decode(2, &[0, 0, 0, 0x01]);
            assert!(
                result.is_ok(),
                "две последовательности обязаны читаться: {:?}",
                result
            );
            assert_eq!(
                alloc::vec![(0, 3, 1), (0, 3, 1)],
                sequences,
                "две последовательности из одной таблицы"
            );

            // A code above the format's maximum is refused rather than used. The variant is
            // `MissingByteForRleMlTable`, which says the wrong thing - the byte is present, its value
            // is too large - and the same wrong variant is returned for an oversized literal-length
            // code. Recorded here so a change to the variant shows up, and noted in
            // `docs/mutation-baseline.md` as a defect rather than frozen as correct.
            let (result, sequences) = decode(1, &[0, 32, 0, 0x01]);
            assert!(
                matches!(result, Err(DecodeSequenceError::MissingByteForRleMlTable)),
                "слишком большой код смещения обязан отвергаться, получено: {:?}",
                result
            );
            assert!(
                sequences.is_empty(),
                "отвергнутый блок не даёт последовательностей"
            );

            // Missing the byte for a table is also refused, and that variant does name the table.
            let (result, _) = decode(1, &[0, 0]);
            assert!(
                matches!(result, Err(DecodeSequenceError::MissingByteForRleMlTable)),
                "без байта ml-таблицы обязан быть отказ, получено: {:?}",
                result
            );

            // The padding guard: more than eight zero bits before the marker is not a valid end.
            let (result, _) = decode(1, &[0, 0, 0, 0x00]);
            assert!(
                matches!(result, Err(DecodeSequenceError::ExtraPadding { .. })),
                "поток без маркера обязан отвергаться, получено: {:?}",
                result
            );
        },
    );
}

/// Mutation-debt tests for the sequence section decoder.
///
/// These build the sequence section by hand: table distributions are built directly into the
/// scratch, and the reversed bit stream is packed from the exact bits the format reads (padding
/// zeros, the `1` end marker, then the FSE initial states, sequence extras and state updates in
/// the order the decoder consumes them). The expected sequences are computed from the FSE tables
/// and the format's code tables, so a change in update order, a skipped update, or arithmetic in
/// the value lookup shows up as a different sequence rather than being hidden by a round trip.
#[cfg(test)]
mod mutation_debt {
    use super::*;
    use crate::bit_io::BitWriter;
    use crate::fse::fse_encoder::{build_table_from_probabilities, description_bits};
    use crate::fse::{Entry, FSETable};
    use alloc::vec;

    /// The bit stream in consumption order, packed into the byte array the reversed reader sees.
    /// The reader consumes bytes from the end to the start, each byte MSB first.
    fn pack_stream(bits: &[bool], padding: usize) -> Vec<u8> {
        let mut all = Vec::with_capacity(padding + 1 + bits.len());
        all.resize(padding, false);
        all.push(true);
        all.extend_from_slice(bits);
        let nbytes = all.len().div_ceil(8);
        let mut out = vec![0u8; nbytes];
        for (k, bit) in all.iter().enumerate() {
            if *bit {
                let byte = nbytes - 1 - k / 8;
                let bit_in_byte = 7 - (k % 8);
                out[byte] |= 1u8 << bit_in_byte;
            }
        }
        out
    }

    /// Exact stream: choose the padding so marker + data fill whole bytes.
    fn exact_stream(bits: &[bool]) -> Vec<u8> {
        let padding = (8 - ((1 + bits.len()) % 8)) % 8;
        pack_stream(bits, padding)
    }

    fn push_bits(bits: &mut Vec<bool>, value: u64, count: u8) {
        for shift in (0..count).rev() {
            bits.push(((value >> shift) & 1) != 0);
        }
    }

    fn mask(value: u64, count: u8) -> u64 {
        if count == 0 {
            0
        } else {
            value & ((1u64 << count) - 1)
        }
    }

    fn single_symbol_table(symbol: u8, acc_log: u8) -> FSETable {
        let mut table = FSETable::new(symbol);
        let mut probs = vec![0i32; symbol as usize + 1];
        probs[symbol as usize] = 1i32 << acc_log;
        table.build_from_probabilities(acc_log, &probs).unwrap();
        table
    }

    fn two_symbol_table(acc_log: u8) -> FSETable {
        let mut table = FSETable::new(1);
        let half = 1i32 << (acc_log - 1);
        table
            .build_from_probabilities(acc_log, &[half, half])
            .unwrap();
        table
    }

    /// A table with one rare symbol of probability 1 and one very common symbol. The rare
    /// symbol's entry has `num_bits == acc_log` and `base_line == 0`, and updating with the
    /// entry's own index selects it again, so a stream can stay on that symbol and consume a full
    /// `acc_log` update bits per sequence. Used to make large, exact streams for the fast loop.
    fn rare_symbol_table(symbol: u8, acc_log: u8) -> (FSETable, u32, u64) {
        assert_ne!(symbol, 0);
        let mut table = FSETable::new(symbol);
        let mut probs = vec![0i32; symbol as usize + 1];
        probs[0] = (1i32 << acc_log) - 1;
        probs[symbol as usize] = 1;
        table.build_from_probabilities(acc_log, &probs).unwrap();
        let index = table
            .decode
            .iter()
            .position(|entry| entry.symbol == symbol && entry.base_line == 0)
            .expect("the rare symbol must have its entry");
        let entry = table.decode[index];
        assert_eq!(entry.num_bits, acc_log);
        (table, index as u32, index as u64)
    }

    fn state_with_symbol(table: &FSETable, symbol: u8) -> u32 {
        table
            .decode
            .iter()
            .position(|entry| entry.symbol == symbol && entry.num_bits > 0)
            .expect("a state with the symbol and a non-zero update") as u32
    }

    fn state_changing_symbol(table: &FSETable) -> (u32, u64) {
        for (index, entry) in table.decode.iter().enumerate() {
            for add in 0..(1u32 << entry.num_bits) {
                let next = table.decode[entry.base_line as usize + add as usize];
                if next.symbol != entry.symbol {
                    return (index as u32, add as u64);
                }
            }
        }
        panic!("no state transition changes the symbol");
    }

    #[derive(Clone, Copy)]
    enum Source<'a> {
        Rle(u8),
        Fse {
            table: &'a FSETable,
            init_state: u32,
            update_add: u64,
        },
    }

    /// Build a bit stream and the sequences it must produce.
    ///
    /// `sources` are [literal length, offset, match length]. Initial states are read in that
    /// order (`ll, of, ml`), but state updates are read in `ll, ml, of` order, as the decoder does.
    fn plan_sequences(
        sources: [Source<'_>; 3],
        num_sequences: usize,
        extras: &[(u64, u64, u64)],
    ) -> (Vec<u8>, Vec<(u32, u32, u32)>) {
        assert_eq!(extras.len(), num_sequences);
        let mut bits = Vec::new();
        let mut entries: [Option<Entry>; 3] = [None; 3];
        for (idx, source) in sources.iter().enumerate() {
            if let Source::Fse {
                table, init_state, ..
            } = source
            {
                push_bits(&mut bits, u64::from(*init_state), table.accuracy_log);
                entries[idx] = Some(table.decode[*init_state as usize]);
            }
        }

        let mut sequences = Vec::with_capacity(num_sequences);
        for seq_idx in 0..num_sequences {
            let mut codes = [0u8; 3];
            for idx in 0..3 {
                codes[idx] = match sources[idx] {
                    Source::Rle(symbol) => symbol,
                    Source::Fse { .. } => entries[idx].unwrap().symbol,
                };
            }
            let (ll_code, of_code, ml_code) = (codes[0], codes[1], codes[2]);
            let (ll_value, ll_num_bits) = lookup_ll_code(ll_code);
            let (ml_value, ml_num_bits) = lookup_ml_code(ml_code);
            assert!(of_code <= MAX_OFFSET_CODE);

            let (obits, ml_add, ll_add) = extras[seq_idx];
            let obits = mask(obits, of_code);
            let ml_add = mask(ml_add, ml_num_bits);
            let ll_add = mask(ll_add, ll_num_bits);
            push_bits(&mut bits, obits, of_code);
            push_bits(&mut bits, ml_add, ml_num_bits);
            push_bits(&mut bits, ll_add, ll_num_bits);

            let offset = obits as u32 + (1u32 << of_code);
            sequences.push((ll_value + ll_add as u32, ml_value + ml_add as u32, offset));

            if seq_idx + 1 < num_sequences {
                for idx in [0usize, 2, 1] {
                    if let Source::Fse {
                        table, update_add, ..
                    } = sources[idx]
                    {
                        let entry = entries[idx].unwrap();
                        let add = mask(update_add, entry.num_bits);
                        push_bits(&mut bits, add, entry.num_bits);
                        entries[idx] = Some(table.decode[entry.base_line as usize + add as usize]);
                    }
                }
            }
        }
        (exact_stream(&bits), sequences)
    }

    fn header(num_sequences: u8, mode_byte: u8) -> SequencesHeader {
        let mut header = SequencesHeader::new();
        header
            .parse_from_header(&[num_sequences, mode_byte])
            .expect("sequence header");
        header
    }

    fn decode(
        section: &SequencesHeader,
        source: &[u8],
        scratch: &mut FSEScratch,
    ) -> (Result<(), DecodeSequenceError>, Vec<(u32, u32, u32)>) {
        let mut target = Vec::new();
        let result = decode_sequences(section, source, scratch, &mut target);
        let sequences = target.iter().map(|s| (s.ll, s.ml, s.of)).collect();
        (result, sequences)
    }

    fn mode(ll: u8, of: u8, ml: u8) -> u8 {
        (ll << 6) | (of << 4) | (ml << 2)
    }

    fn serialize_fse_table(probs: &[i32], acc_log: u8) -> Vec<u8> {
        let table = build_table_from_probabilities(probs, acc_log);
        let mut writer = BitWriter::new();
        table.write_table(&mut writer);
        let bytes = writer.dump();
        assert_eq!(bytes.len(), description_bits(probs, acc_log).div_ceil(8));
        bytes
    }

    #[test]
    fn predefined_distributions_and_accuracy_logs_match_the_format() {
        assert_eq!(6, LL_DEFAULT_ACC_LOG);
        assert_eq!(6, ML_DEFAULT_ACC_LOG);
        assert_eq!(5, OF_DEFAULT_ACC_LOG);
        assert_eq!(
            [
                4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1,
                1, 1, 1, 1, -1, -1, -1, -1,
            ],
            LITERALS_LENGTH_DEFAULT_DISTRIBUTION
        );
        assert_eq!(
            [
                1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
            ],
            MATCH_LENGTH_DEFAULT_DISTRIBUTION
        );
        assert_eq!(
            [
                1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1,
                -1, -1,
            ],
            OFFSET_DEFAULT_DISTRIBUTION
        );
        assert_eq!(9, LL_MAX_LOG);
        assert_eq!(9, ML_MAX_LOG);
        assert_eq!(8, OF_MAX_LOG);
    }

    #[test]
    fn code_lookup_tables_cover_every_legal_code() {
        // Every literal-length code through the RLE path: the missing table writes nothing, and
        // the extra bits are added to the value from the code table.
        const LL_CODES: [(u32, u8); 36] = [
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 0),
            (4, 0),
            (5, 0),
            (6, 0),
            (7, 0),
            (8, 0),
            (9, 0),
            (10, 0),
            (11, 0),
            (12, 0),
            (13, 0),
            (14, 0),
            (15, 0),
            (16, 1),
            (18, 1),
            (20, 1),
            (22, 1),
            (24, 2),
            (28, 2),
            (32, 3),
            (40, 3),
            (48, 4),
            (64, 6),
            (128, 7),
            (256, 8),
            (512, 9),
            (1024, 10),
            (2048, 11),
            (4096, 12),
            (8192, 13),
            (16384, 14),
            (32768, 15),
            (65536, 16),
        ];
        for (code, &(value, num_bits)) in LL_CODES.iter().enumerate() {
            let extra_value = if num_bits == 0 {
                0
            } else {
                ((1u64 << num_bits) - 1) ^ 0b1010_0101
            };
            let extra_value = mask(extra_value, num_bits);
            let source = [code as u8, 0, 0];
            let bits = {
                let mut bits = Vec::new();
                push_bits(&mut bits, extra_value, num_bits);
                exact_stream(&bits)
            };
            let mut full = source.to_vec();
            full.extend_from_slice(&bits);
            let mut scratch = FSEScratch::new();
            let (result, sequences) = decode(&header(1, mode(1, 1, 1)), &full, &mut scratch);
            assert!(result.is_ok(), "ll code {} failed: {:?}", code, result);
            assert_eq!(
                vec![(value + extra_value as u32, 3, 1)],
                sequences,
                "ll code {}",
                code
            );
        }

        // The same for every match-length code: code 0..=31 is value + 3, and the remaining
        // rows carry their own value and number of extra bits.
        const ML_CODES: [(u32, u8); 53] = [
            (3, 0),
            (4, 0),
            (5, 0),
            (6, 0),
            (7, 0),
            (8, 0),
            (9, 0),
            (10, 0),
            (11, 0),
            (12, 0),
            (13, 0),
            (14, 0),
            (15, 0),
            (16, 0),
            (17, 0),
            (18, 0),
            (19, 0),
            (20, 0),
            (21, 0),
            (22, 0),
            (23, 0),
            (24, 0),
            (25, 0),
            (26, 0),
            (27, 0),
            (28, 0),
            (29, 0),
            (30, 0),
            (31, 0),
            (32, 0),
            (33, 0),
            (34, 0),
            (35, 1),
            (37, 1),
            (39, 1),
            (41, 1),
            (43, 2),
            (47, 2),
            (51, 3),
            (59, 3),
            (67, 4),
            (83, 4),
            (99, 5),
            (131, 7),
            (259, 8),
            (515, 9),
            (1027, 10),
            (2051, 11),
            (4099, 12),
            (8195, 13),
            (16387, 14),
            (32771, 15),
            (65539, 16),
        ];
        for (code, &(value, num_bits)) in ML_CODES.iter().enumerate() {
            let extra_value = if num_bits == 0 {
                0
            } else {
                ((1u64 << num_bits) - 1) ^ 0b0101_1010
            };
            let extra_value = mask(extra_value, num_bits);
            let bits = {
                let mut bits = Vec::new();
                push_bits(&mut bits, extra_value, num_bits);
                exact_stream(&bits)
            };
            let mut full = vec![0u8, 0, code as u8];
            full.extend_from_slice(&bits);
            let mut scratch = FSEScratch::new();
            let (result, sequences) = decode(&header(1, mode(1, 1, 1)), &full, &mut scratch);
            assert!(result.is_ok(), "ml code {} failed: {:?}", code, result);
            assert_eq!(
                vec![(0, value + extra_value as u32, 1)],
                sequences,
                "ml code {}",
                code
            );
        }
    }

    #[test]
    fn rle_tables_accept_the_maximum_code_of_each_kind_and_reject_extra_stream_bits() {
        let all_rle = mode(1, 1, 1);

        // The maximum legal code in each table is accepted, not rejected by an off-by-one on the
        // `>` range check.
        let ll_table = [Source::Rle(35), Source::Rle(0), Source::Rle(0)];
        let (stream, expected) = plan_sequences(ll_table, 1, &[(0, 0, 0x1234)]);
        let mut source = vec![35u8, 0, 0];
        source.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        let (result, sequences) = decode(&header(1, all_rle), &source, &mut scratch);
        assert!(result.is_ok(), "ll 35 must decode: {:?}", result);
        assert_eq!(expected, sequences);

        let of_table = [Source::Rle(0), Source::Rle(31), Source::Rle(0)];
        let (stream, expected) = plan_sequences(of_table, 1, &[(0x1234_5678, 0, 0)]);
        let mut source = vec![0u8, 31, 0];
        source.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        let (result, sequences) = decode(&header(1, all_rle), &source, &mut scratch);
        assert!(result.is_ok(), "of 31 must decode: {:?}", result);
        assert_eq!(expected, sequences);

        let ml_table = [Source::Rle(0), Source::Rle(0), Source::Rle(52)];
        let (stream, expected) = plan_sequences(ml_table, 1, &[(0, 0x4321, 0)]);
        let mut source = vec![0u8, 0, 52];
        source.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        let (result, sequences) = decode(&header(1, all_rle), &source, &mut scratch);
        assert!(result.is_ok(), "ml 52 must decode: {:?}", result);
        assert_eq!(expected, sequences);

        // Leftover bits after the last sequence are reported as ExtraBits, with the exact count.
        // `0x80` places the marker in the first bit read and consumes no data bits, leaving seven.
        let mut scratch = FSEScratch::new();
        let (result, _) = decode(&header(1, all_rle), &[0, 0, 0, 0x80], &mut scratch);
        assert!(
            matches!(
                result,
                Err(DecodeSequenceError::ExtraBits { bits_remaining: 7 })
            ),
            "leftover bits must be reported, got: {:?}",
            result
        );

        // A stream that ends before the one extra bit required by literal-length code 16 is
        // NotEnoughBytesForNumSequences, not a successful decode.
        let mut scratch = FSEScratch::new();
        let (result, _) = decode(&header(1, all_rle), &[16, 0, 0, 0x01], &mut scratch);
        assert!(
            matches!(
                result,
                Err(DecodeSequenceError::NotEnoughBytesForNumSequences)
            ),
            "truncated stream must be NotEnoughBytesForNumSequences, got: {:?}",
            result
        );
    }

    #[test]
    fn rle_mixed_tables_update_state_between_sequences_only() {
        // Literal lengths are RLE, offsets and match lengths are FSE: mixed modes must take the
        // RLE path (not the without-RLE one), and the FSE states have to be updated after the
        // first sequence but never after the last.
        let of_table = two_symbol_table(5);
        let ml_table = two_symbol_table(5);
        let (of_init, of_add) = state_changing_symbol(&of_table);
        let (ml_init, ml_add) = state_changing_symbol(&ml_table);
        let sources = [
            Source::Rle(0),
            Source::Fse {
                table: &of_table,
                init_state: of_init,
                update_add: of_add,
            },
            Source::Fse {
                table: &ml_table,
                init_state: ml_init,
                update_add: ml_add,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 2, &[(0, 0, 0), (0, 0, 0)]);
        let mut source = vec![0u8];
        source.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        // ll RLE, of repeat, ml repeat: maybe_update only reads the one ll byte.
        let section = header(2, mode(1, 3, 3));
        let (result, sequences) = decode(&section, &source, &mut scratch);
        assert!(result.is_ok(), "mixed RLE must decode: {:?}", result);
        assert_eq!(expected, sequences);

        // The mirror case: only the offset table is RLE. The dispatch condition has three
        // operands, so a short-circuit change in the second `||` is only visible when the first
        // two tables are not RLE and the offset one is.
        let ll_table = two_symbol_table(5);
        let ml_table = two_symbol_table(5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: state_with_symbol(&ll_table, 1),
                update_add: 0,
            },
            Source::Rle(1),
            Source::Fse {
                table: &ml_table,
                init_state: state_with_symbol(&ml_table, 1),
                update_add: 0,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 2, &[(0, 0, 0), (0, 0, 0)]);
        let mut source = vec![1u8];
        source.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.match_lengths = ml_table;
        // ll repeat, of RLE, ml repeat: maybe_update reads the offset byte at index 0.
        let section = header(2, mode(3, 1, 3));
        let (result, sequences) = decode(&section, &source, &mut scratch);
        assert!(result.is_ok(), "mixed offset RLE must decode: {:?}", result);
        assert_eq!(expected, sequences);
    }

    #[test]
    fn predefined_mode_decodes_exact_sequences_without_rle() {
        let mut ll = FSETable::new(MAX_LITERAL_LENGTH_CODE);
        ll.build_from_probabilities(
            LL_DEFAULT_ACC_LOG,
            &Vec::from(&LITERALS_LENGTH_DEFAULT_DISTRIBUTION[..]),
        )
        .unwrap();
        let mut of = FSETable::new(MAX_OFFSET_CODE);
        of.build_from_probabilities(
            OF_DEFAULT_ACC_LOG,
            &Vec::from(&OFFSET_DEFAULT_DISTRIBUTION[..]),
        )
        .unwrap();
        let mut ml = FSETable::new(MAX_MATCH_LENGTH_CODE);
        ml.build_from_probabilities(
            ML_DEFAULT_ACC_LOG,
            &Vec::from(&MATCH_LENGTH_DEFAULT_DISTRIBUTION[..]),
        )
        .unwrap();

        let ll_init = state_with_symbol(&ll, 16);
        let of_init = state_with_symbol(&of, 10);
        let ml_init = state_with_symbol(&ml, 32);
        let sources = [
            Source::Fse {
                table: &ll,
                init_state: ll_init,
                update_add: 0,
            },
            Source::Fse {
                table: &of,
                init_state: of_init,
                update_add: 0,
            },
            Source::Fse {
                table: &ml,
                init_state: ml_init,
                update_add: 0,
            },
        ];
        let extras = [(0b101, 0b11, 0b1), (0b010, 0b01, 0b0)];
        let (stream, expected) = plan_sequences(sources, 2, &extras);
        let mut scratch = FSEScratch::new();
        let (result, sequences) = decode(&header(2, mode(0, 0, 0)), &stream, &mut scratch);
        assert!(result.is_ok(), "predefined decode failed: {:?}", result);
        assert_eq!(expected, sequences);
        assert_eq!(6, scratch.literal_lengths.accuracy_log);
        assert_eq!(5, scratch.offsets.accuracy_log);
        assert_eq!(6, scratch.match_lengths.accuracy_log);
        assert!(scratch.ll_rle.is_none());
        assert!(scratch.of_rle.is_none());
        assert!(scratch.ml_rle.is_none());
    }

    #[test]
    fn fse_compressed_mode_reads_the_three_table_descriptions_in_order() {
        // Three different distributions, so the three descriptions have different lengths.
        // With equal lengths, `bytes_read *= bytes` can coincidentally equal `bytes_read += bytes`
        // (2 * 2 == 2 + 2) and the index arithmetic would not be observable.
        let ll_probs = [16i32, 16];
        let of_probs = [8i32, 8, 8, 8];
        let ml_probs = [4i32, 4, 4, 4, 4, 4, 4, 4];
        let ll_desc = serialize_fse_table(&ll_probs, 5);
        let of_desc = serialize_fse_table(&of_probs, 5);
        let ml_desc = serialize_fse_table(&ml_probs, 5);
        let ll_len = ll_desc.len();
        let of_len = of_desc.len();
        let ml_len = ml_desc.len();
        assert_ne!(ll_len * of_len, ll_len + of_len);
        assert_ne!((ll_len + of_len) * ml_len, ll_len + of_len + ml_len);

        let mut ll = FSETable::new(MAX_LITERAL_LENGTH_CODE);
        ll.build_from_probabilities(5, &ll_probs).unwrap();
        let mut of = FSETable::new(MAX_OFFSET_CODE);
        of.build_from_probabilities(5, &of_probs).unwrap();
        let mut ml = FSETable::new(MAX_MATCH_LENGTH_CODE);
        ml.build_from_probabilities(5, &ml_probs).unwrap();

        let sources = [
            Source::Fse {
                table: &ll,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml,
                init_state: 0,
                update_add: 0,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 2, &[(0, 0, 0), (0, 0, 0)]);
        let mut source = Vec::new();
        source.extend_from_slice(&ll_desc);
        source.extend_from_slice(&of_desc);
        source.extend_from_slice(&ml_desc);
        source.extend_from_slice(&stream);

        // All three tables FSE-compressed.
        let mut scratch = FSEScratch::new();
        let (result, sequences) = decode(&header(2, mode(2, 2, 2)), &source, &mut scratch);
        assert!(result.is_ok(), "FSE table decode failed: {:?}", result);
        assert_eq!(expected, sequences);
        assert_eq!(5, scratch.literal_lengths.accuracy_log);
        assert_eq!(5, scratch.offsets.accuracy_log);
        assert_eq!(5, scratch.match_lengths.accuracy_log);
        assert!(scratch.ll_rle.is_none());
        assert!(scratch.of_rle.is_none());
        assert!(scratch.ml_rle.is_none());
    }

    #[test]
    fn repeat_mode_keeps_the_prepared_tables() {
        let ll_table = two_symbol_table(5);
        let of_table = two_symbol_table(5);
        let ml_table = two_symbol_table(5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: state_with_symbol(&ll_table, 1),
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: state_with_symbol(&of_table, 1),
                update_add: 1,
            },
            Source::Fse {
                table: &ml_table,
                init_state: state_with_symbol(&ml_table, 1),
                update_add: 1,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 2, &[(1, 1, 0), (0, 1, 0)]);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(2, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "repeat mode failed: {:?}", result);
        assert_eq!(expected, sequences);
        assert_eq!(5, scratch.literal_lengths.accuracy_log);
        assert_eq!(5, scratch.offsets.accuracy_log);
        assert_eq!(5, scratch.match_lengths.accuracy_log);
    }

    #[test]
    fn without_rle_accepts_the_maximum_offset_code_and_reports_stream_errors() {
        // Offset code 31 is legal in the without-RLE path too: it must decode to `1 << 31`, not
        // be rejected by the `> MAX_OFFSET_CODE` check.
        let ll_table = single_symbol_table(0, 5);
        let of_table = single_symbol_table(31, 5);
        let ml_table = single_symbol_table(0, 5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: 0,
                update_add: 0,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 1, &[(0x1234_5678, 0, 0)]);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(1, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "offset code 31 must decode: {:?}", result);
        assert_eq!(expected, sequences);
        assert_eq!(1u32 << 31, sequences[0].2 - 0x1234_5678);

        // A zero byte before the stream is consumed last: it leaves eight extra bits. The
        // offset symbol is 1, so each decoded sequence consumes one bit and a decoder stuck
        // re-reading the same sequence cannot spin forever.
        let ll_table = single_symbol_table(0, 5);
        let of_table = single_symbol_table(1, 5);
        let ml_table = single_symbol_table(0, 5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: 0,
                update_add: 0,
            },
        ];
        let (stream, _) = plan_sequences(sources, 1, &[(1, 0, 0)]);
        let mut with_extra = vec![0u8];
        with_extra.extend_from_slice(&stream);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table.clone();
        scratch.offsets = of_table.clone();
        scratch.match_lengths = ml_table.clone();
        let (result, _) = decode(&header(1, mode(3, 3, 3)), &with_extra, &mut scratch);
        assert!(
            matches!(
                result,
                Err(DecodeSequenceError::ExtraBits { bits_remaining: 8 })
            ),
            "extra byte must give ExtraBits(8), got: {:?}",
            result
        );

        // The marker alone is not enough for the three initial states: the reader reports
        // NotEnoughBytesForNumSequences rather than decoding zero states as success.
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, _) = decode(&header(1, mode(3, 3, 3)), &[0x01], &mut scratch);
        assert!(
            matches!(
                result,
                Err(DecodeSequenceError::NotEnoughBytesForNumSequences)
            ),
            "truncated initial state must give NotEnoughBytesForNumSequences, got: {:?}",
            result
        );
    }

    #[test]
    fn without_rle_single_sequence_does_not_update_after_the_last() {
        let ll_table = single_symbol_table(0, 5);
        let of_table = two_symbol_table(5);
        let ml_table = single_symbol_table(0, 5);
        let of_init = state_with_symbol(&of_table, 1);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: of_init,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: 0,
                update_add: 0,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 1, &[(0, 0, 0)]);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(1, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "single sequence failed: {:?}", result);
        assert_eq!(expected, sequences);
    }

    #[test]
    fn without_rle_short_five_sequence_stream_takes_the_tail_loop() {
        // Five sequences but only a few bytes of stream: the fast loop's `byte_idx() > 32`
        // guard must keep it in the checked tail loop, which decodes all five sequences.
        let ll_table = single_symbol_table(0, 5);
        let of_table = single_symbol_table(1, 5);
        let ml_table = single_symbol_table(0, 5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: 0,
                update_add: 0,
            },
        ];
        let extras = [(0, 0, 0), (1, 0, 0), (0, 0, 0), (1, 0, 0), (0, 0, 0)];
        let (stream, expected) = plan_sequences(sources, 5, &extras);
        assert!(
            stream.len() < 32,
            "fixture must stay below the fast-loop guard"
        );
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(5, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "five short sequences failed: {:?}", result);
        assert_eq!(expected, sequences);
    }

    #[test]
    fn without_rle_high_accuracy_stream_takes_the_unrolled_loop() {
        // Accuracy logs at the format maximum (9, 9, 8), rare symbols with `num_bits == acc_log`
        // so every update consumes bits, and large extras on every sequence. Eight sequences make
        // the stream longer than the 32-byte guard so the unrolled loop decodes the first four and
        // the tail loop the last four.
        let (ll_table, ll_init, ll_add) = rare_symbol_table(35, 9);
        let (of_table, of_init, of_add) = rare_symbol_table(25, 8);
        let (ml_table, ml_init, ml_add) = rare_symbol_table(52, 9);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: ll_init,
                update_add: ll_add,
            },
            Source::Fse {
                table: &of_table,
                init_state: of_init,
                update_add: of_add,
            },
            Source::Fse {
                table: &ml_table,
                init_state: ml_init,
                update_add: ml_add,
            },
        ];
        let mut extras = Vec::new();
        for idx in 0..8u64 {
            extras.push((idx + 1, idx + 3, idx + 5));
        }
        let (stream, expected) = plan_sequences(sources, 8, &extras);
        assert!(stream.len() > 40, "fixture must reach the fast loop");
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(8, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "high-accuracy stream failed: {:?}", result);
        assert_eq!(expected, sequences);
    }

    #[test]
    fn without_rle_truncated_stream_at_the_32_byte_guard_returns_error() {
        // A 40-byte stream puts `byte_idx()` exactly at the fast-loop guard boundary: after the
        // first refill during table-state initialization the reader window starts at 40 - 8 = 32.
        // These tables make every decoded sequence read 16 + 25 + 16 extra bits and every state
        // update 9 + 9 + 8 bits, so the four-sequence batch would need 332 bits while only 320
        // exist. The original `> 32` keeps the batch in the checked tail loop, which pads the
        // missing bits and reports NotEnoughBytesForNumSequences after four sequences; a `>= 32`
        // or `== 32` guard enters the unchecked loop and underflows in `refill_unchecked`.
        let (ll_table, ll_init, ll_add) = rare_symbol_table(35, 9);
        let (of_table, of_init, of_add) = rare_symbol_table(25, 8);
        let (ml_table, ml_init, ml_add) = rare_symbol_table(52, 9);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: ll_init,
                update_add: ll_add,
            },
            Source::Fse {
                table: &of_table,
                init_state: of_init,
                update_add: of_add,
            },
            Source::Fse {
                table: &ml_table,
                init_state: ml_init,
                update_add: ml_add,
            },
        ];
        let mut extras = Vec::new();
        for idx in 0..5u64 {
            extras.push((idx + 1, idx + 3, idx + 5));
        }
        let (stream, _) = plan_sequences(sources, 5, &extras);
        assert!(stream.len() > 40, "полный поток обязан быть длиннее среза");
        let truncated = stream[stream.len() - 40..].to_vec();
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(5, mode(3, 3, 3)), &truncated, &mut scratch);
        assert!(
            matches!(
                result,
                Err(DecodeSequenceError::NotEnoughBytesForNumSequences)
            ),
            "усечённый поток на границе 32 байт обязан дать NotEnoughBytes, получено: {:?}",
            result
        );
        assert_eq!(
            4,
            sequences.len(),
            "до ошибки успевают декодироваться 4 последовательности"
        );
    }

    #[test]
    fn without_rle_low_accuracy_logs_do_not_break_the_bit_budget() {
        // A literal-length table with a smaller accuracy log than the match-length table: the
        // three logs are added, and a subtraction here underflows.
        let (ll_table, ll_init, ll_add) = (single_symbol_table(0, 5), 0u32, 0u64);
        let (ml_table, ml_init, ml_add) = (single_symbol_table(0, 9), 0u32, 0u64);
        let of_table = single_symbol_table(1, 5);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: ll_init,
                update_add: ll_add,
            },
            Source::Fse {
                table: &of_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: ml_init,
                update_add: ml_add,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 1, &[(1, 0, 0)]);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(1, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(result.is_ok(), "low/high log pair failed: {:?}", result);
        assert_eq!(expected, sequences);

        // Two very small accuracy logs whose sum is below the offset log: the original
        // `(ll + ml) + of` succeeds, while turning the second `+` into `-` underflows.
        let (ll_table, _, _) = rare_symbol_table(1, 2);
        let (ml_table, _, _) = rare_symbol_table(2, 2);
        let of_table = single_symbol_table(1, 8);
        let sources = [
            Source::Fse {
                table: &ll_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &of_table,
                init_state: 0,
                update_add: 0,
            },
            Source::Fse {
                table: &ml_table,
                init_state: 0,
                update_add: 0,
            },
        ];
        let (stream, expected) = plan_sequences(sources, 1, &[(1, 0, 0)]);
        let mut scratch = FSEScratch::new();
        scratch.literal_lengths = ll_table;
        scratch.offsets = of_table;
        scratch.match_lengths = ml_table;
        let (result, sequences) = decode(&header(1, mode(3, 3, 3)), &stream, &mut scratch);
        assert!(
            result.is_ok(),
            "small logs under offset log failed: {:?}",
            result
        );
        assert_eq!(expected, sequences);
    }

    #[test]
    fn extra_padding_past_seven_zero_bits_reports_the_count() {
        with_deadline(
            "extra_padding_past_seven_zero_bits_reports_the_count",
            90,
            || {
                // Eight zero padding bits followed by the marker: the loop counts nine before it
                // sees the `1`, which is one past the format limit of seven zero bits.
                let stream = pack_stream(&[], 8);
                assert_eq!(vec![0x80, 0x00], stream, "восемь нулей и маркер");
                let mut source = vec![0u8, 0, 0];
                source.extend_from_slice(&stream);
                let mut scratch = FSEScratch::new();
                let (result, sequences) = decode(&header(1, mode(1, 1, 1)), &source, &mut scratch);
                assert!(
                    matches!(
                        result,
                        Err(DecodeSequenceError::ExtraPadding { skipped_bits: 9 })
                    ),
                    "девять нулей перед маркером обязаны дать ExtraPadding(9), получено: {:?}",
                    result
                );
                assert!(
                    sequences.is_empty(),
                    "отвергнутый поток не даёт последовательностей"
                );
            },
        );
    }
}
