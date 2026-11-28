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
}
