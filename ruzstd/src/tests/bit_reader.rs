#[test]
fn test_bitreader_reversed() {
    use crate::bit_io::BitReaderReversed;

    let encoded: [u8; 16] = [
        0xC1, 0x41, 0x08, 0x00, 0x00, 0xEC, 0xC8, 0x96, 0x42, 0x79, 0xD4, 0xBC, 0xF7, 0x2C, 0xD5,
        0x48,
    ];
    //just the u128 in encoded
    let num_rev: u128 = 0x48_D5_2C_F7_BC_D4_79_42_96_C8_EC_00_00_08_41_C1;

    let mut br = BitReaderReversed::new(&encoded[..]);
    let mut accumulator = 0;
    let mut bits_read = 0;
    let mut x = 0;

    loop {
        x += 3;
        //semi random access pattern
        let mut num_bits = x % 16;
        if bits_read > 128 - num_bits {
            num_bits = 128 - bits_read;
        }

        let bits = br.get_bits(num_bits);
        bits_read += num_bits;
        accumulator |= u128::from(bits) << (128 - bits_read);
        if bits_read >= 128 {
            break;
        }
    }

    if accumulator != num_rev {
        panic!(
            "Bitreader failed somewhere. Accumulated bits: {:?}, Should be: {:?}",
            accumulator, num_rev
        );
    }
}

#[test]
fn test_bitreader_normal() {
    use crate::bit_io::BitReader;

    let encoded: [u8; 16] = [
        0xC1, 0x41, 0x08, 0x00, 0x00, 0xEC, 0xC8, 0x96, 0x42, 0x79, 0xD4, 0xBC, 0xF7, 0x2C, 0xD5,
        0x48,
    ];
    //just the u128 in encoded
    let num: u128 = 0x48_D5_2C_F7_BC_D4_79_42_96_C8_EC_00_00_08_41_C1;

    let mut br = BitReader::new(&encoded[..]);
    let mut accumulator = 0;
    let mut bits_read = 0;
    let mut x = 0;

    loop {
        x += 3;
        //semi random access pattern
        let mut num_bits = x % 16;
        if bits_read > 128 - num_bits {
            num_bits = 128 - bits_read;
        }

        let bits = br.get_bits(num_bits).unwrap();
        accumulator |= u128::from(bits) << bits_read;
        bits_read += num_bits;
        if bits_read >= 128 {
            break;
        }
    }

    if accumulator != num {
        panic!(
            "Bitreader failed somewhere. Accumulated bits: {:?}, Should be: {:?}",
            accumulator, num
        );
    }
}

/// The bookkeeping around the read position: `bits_read`, `return_bits`, and the request limit.
///
/// `return_bits` exists so a decoder can un-read a few bits it speculatively consumed; a wrong
/// subtraction there silently shifts every following symbol. The `n > idx` guard is the only
/// thing keeping it from wrapping `idx` past zero, and `get_bits(65)` is the other half of the
/// same contract: the reader is 64 bits wide and says so instead of returning garbage.
#[test]
fn bit_reader_position_bookkeeping() {
    use crate::bit_io::BitReader;
    use crate::bit_io::GetBitsError;

    // The reader is LSB-first: `get_bits(4)` on the first byte yields its four low bits.
    let data = [0b1010_0101u8, 0b0000_1111];
    let mut br = BitReader::new(&data[..]);
    assert_eq!(0, br.bits_read(), "a fresh reader has read nothing");

    let first = br.get_bits(4).unwrap();
    assert_eq!(0b0101, first, "the low four bits of the first byte");
    assert_eq!(4, br.bits_read());

    // Give three back: the next read must see the bits that were at positions 1..4, which is
    // the value shifted down by one - a wrong subtraction would return 0 or shift the stream.
    br.return_bits(3);
    assert_eq!(1, br.bits_read());
    assert_eq!(
        (first >> 1) & 0b111,
        br.get_bits(3).unwrap(),
        "return_bits did not return the bits"
    );

    // Asking for more bits than a u64 can hold is refused, not truncated.
    assert!(matches!(
        br.get_bits(65),
        Err(GetBitsError::TooManyBits {
            num_requested_bits: 65,
            limit: 64
        })
    ));
}

/// Returning more bits than were read would wrap `idx` and make the reader report a position
/// outside the input.
#[test]
#[should_panic(expected = "Cant return this many bits")]
fn return_bits_refuses_more_than_were_read() {
    use crate::bit_io::BitReader;

    let data = [0xFFu8];
    let mut br = BitReader::new(&data[..]);
    br.get_bits(2).unwrap();
    br.return_bits(3);
}

/// `return_bits` accepts returning exactly the number of bits already read (position zero) and
/// strictly fewer, and the next read observes the restored position.
#[test]
fn return_bits_accepts_exact_position_and_neighbors() {
    use crate::bit_io::BitReader;

    let data = [0b1010_0101u8, 0b0000_1111];
    let mut br = BitReader::new(&data[..]);

    assert_eq!(0xA5, br.get_bits(8).unwrap());
    assert_eq!(8, br.bits_read());
    assert_eq!(8, br.bits_left());

    // Exact equality: returning all eight read bits is allowed, not a panic.
    br.return_bits(8);
    assert_eq!(0, br.bits_read());
    assert_eq!(16, br.bits_left());
    assert_eq!(0xA5, br.get_bits(8).unwrap());

    // Neighbor below the boundary: returning five of eight leaves a position of three, so the
    // next three bits come from bits 3..6 of the first byte (0b100 in LSB-first order).
    br.return_bits(5);
    assert_eq!(3, br.bits_read());
    assert_eq!(13, br.bits_left());
    assert_eq!(0b100, br.get_bits(3).unwrap());
    assert_eq!(6, br.bits_read());

    // Exact equality again at a non-byte position, then one more exact return to zero.
    br.return_bits(6);
    assert_eq!(0, br.bits_read());
    br.return_bits(0);
    assert_eq!(0, br.bits_read());
    assert_eq!(0xA5, br.get_bits(8).unwrap());
}

/// The 64-bit request limit is inclusive: 64 bits is served in full, 65 is refused with the
/// exact `TooManyBits` payload and message, leaving the read position untouched.
#[test]
fn get_bits_accepts_64_bits_and_rejects_65() {
    use crate::bit_io::BitReader;
    use crate::bit_io::GetBitsError;

    let data = [0x01u8, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
    let full = 0xEFCD_AB89_6745_2301u64;

    let mut br = BitReader::new(&data[..]);
    assert_eq!(full, br.get_bits(64).unwrap());
    assert_eq!(64, br.bits_read());
    assert_eq!(0, br.bits_left());

    // Neighbor below: 63 bits leaves the top bit for a following one-bit read.
    let mut br = BitReader::new(&data[..]);
    assert_eq!(0x6FCD_AB89_6745_2301u64, br.get_bits(63).unwrap());
    assert_eq!(63, br.bits_read());
    assert_eq!(1, br.bits_left());
    assert_eq!(1, br.get_bits(1).unwrap());
    assert_eq!(64, br.bits_read());

    // Neighbor above: 65 bits is rejected without advancing.
    let mut br = BitReader::new(&data[..]);
    let err = br.get_bits(65).unwrap_err();
    assert!(matches!(
        err,
        GetBitsError::TooManyBits {
            num_requested_bits: 65,
            limit: 64
        }
    ));
    assert_eq!(
        "Cant serve this request. The reader is limited to 64 bits, requested 65 bits",
        std::format!("{err}")
    );
    assert_eq!(0, br.bits_read());
    assert_eq!(64, br.bits_left());
}

/// Exactly all remaining bits can be requested and read; one more is refused with the exact
/// `NotEnoughRemainingBits` payload and message.
#[test]
fn get_bits_exact_remaining_boundary_and_neighbors() {
    use crate::bit_io::BitReader;
    use crate::bit_io::GetBitsError;

    let data = [0xA5u8, 0xBC];

    let mut br = BitReader::new(&data[..]);
    assert_eq!(0xBCA5, br.get_bits(16).unwrap());
    assert_eq!(16, br.bits_read());
    assert_eq!(0, br.bits_left());

    let err = br.get_bits(1).unwrap_err();
    assert!(matches!(
        err,
        GetBitsError::NotEnoughRemainingBits {
            requested: 1,
            remaining: 0
        }
    ));
    assert_eq!(
        "Can't read 1 bits, only have 0 bits left",
        std::format!("{err}")
    );

    // Neighbor below with one bit left, then exact consumption of that last bit.
    let mut br = BitReader::new(&data[..]);
    assert_eq!(0x3CA5, br.get_bits(15).unwrap());
    assert_eq!(1, br.bits_left());
    assert_eq!(1, br.get_bits(1).unwrap());
    assert_eq!(0, br.bits_left());

    // Neighbor above the remaining count (17 requested, 16 remaining).
    let mut br = BitReader::new(&data[..]);
    let err = br.get_bits(17).unwrap_err();
    assert!(matches!(
        err,
        GetBitsError::NotEnoughRemainingBits {
            requested: 17,
            remaining: 16
        }
    ));
    assert_eq!(
        "Can't read 17 bits, only have 16 bits left",
        std::format!("{err}")
    );
    assert_eq!(0, br.bits_read());
}

/// A multi-byte read that ends exactly on a byte boundary must not enter the trailing-partial-byte
/// branch, which would index the source one byte past the end for an exact-size buffer.
#[test]
fn get_bits_multi_byte_read_ending_on_byte_boundary() {
    use crate::bit_io::BitReader;

    let data = [0xA5u8, 0x3C];
    let mut br = BitReader::new(&data[..]);
    assert_eq!(0b101, br.get_bits(3).unwrap());
    assert_eq!(0x794, br.get_bits(13).unwrap());
    assert_eq!(16, br.bits_read());
    assert_eq!(0, br.bits_left());

    // Adjacent case: one trailing bit is needed after the full byte, so the branch runs and
    // consumes 17 bits total, leaving the high seven bits of the last byte.
    let data = [0xA5u8, 0x3C, 0x71];
    let mut br = BitReader::new(&data[..]);
    assert_eq!(0b101, br.get_bits(3).unwrap());
    assert_eq!(0x2794, br.get_bits(14).unwrap());
    assert_eq!(17, br.bits_read());
    assert_eq!(7, br.bits_left());
    assert_eq!(0x38, br.get_bits(7).unwrap());
    assert_eq!(24, br.bits_read());
    assert_eq!(0, br.bits_left());
}

/// `bits_remaining` counts every source bit from the initial position through a refill, not
/// `index / 8`: exact values before and after partial and full-container reads.
#[test]
fn reversed_bits_remaining_counts_exact_bits() {
    use crate::bit_io::BitReaderReversed;

    let data: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(128, br.bits_remaining());

    assert_eq!(0x7, br.get_bits(3));
    assert_eq!(125, br.bits_remaining());
    assert_eq!(8, br.byte_idx());

    assert_eq!(0x001F_EEDD_CCBB_AA99, br.get_bits(53));
    assert_eq!(72, br.bits_remaining());
    assert_eq!(8, br.byte_idx());

    assert_eq!(0x88, br.get_bits(8));
    assert_eq!(64, br.bits_remaining());
    assert_eq!(8, br.byte_idx());

    // Crossing the container boundary refills and keeps the count exact.
    assert_eq!(0x0, br.get_bits(1));
    assert_eq!(63, br.bits_remaining());
    assert_eq!(0, br.byte_idx());
}

/// `byte_idx` reports the exact unread byte window: table end, after a refill, after a later
/// byte-crossing consume, and the zero end for a short source.
#[test]
fn reversed_byte_idx_reports_exact_window() {
    use crate::bit_io::BitReaderReversed;

    let data: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(16, br.byte_idx());
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!(8, br.byte_idx());
    assert_eq!(0x001D_DBB9_9775_5331, br.get_bits(53));
    assert_eq!(8, br.byte_idx());
    assert_eq!(0x0E, br.get_bits(8));
    assert_eq!(1, br.byte_idx());
    assert_eq!(59, br.bits_remaining());

    let short = [0x12u8, 0x34, 0x56, 0x78];
    let mut br = BitReaderReversed::new(&short);
    assert_eq!(4, br.byte_idx());
    assert_eq!(0, br.get_bits(1));
    assert_eq!(0, br.byte_idx());
    assert_eq!(31, br.bits_remaining());
}

/// The refill check in `get_bits` is strictly greater than 64: exactly 64 consumed+requested bits
/// must not refill early, which is visible in `byte_idx`; 63 and 65 pin the neighbors.
#[test]
fn reversed_get_bits_refill_boundary_at_64() {
    use crate::bit_io::BitReaderReversed;

    let data: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];

    // 64 requested at the initial 64-consumed position is still not a refill.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0, br.get_bits(0));
    assert_eq!(16, br.byte_idx());
    assert_eq!(128, br.bits_remaining());

    // Nonzero exact boundary: 8 + 56 == 64, both inside one refill window.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!(8, br.byte_idx());
    assert_eq!(0x00EE_DDCC_BBAA_9988, br.get_bits(56));
    assert_eq!(8, br.byte_idx());
    assert_eq!(64, br.bits_remaining());
    assert_eq!(0x77, br.get_bits(8));
    assert_eq!(0, br.byte_idx());
    assert_eq!(56, br.bits_remaining());

    // Neighbors: 8 + 55 == 63 does not refill; the following 1 bit makes 64 and still must not.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!(0x0077_6EE6_5DD5_4CC4, br.get_bits(55));
    assert_eq!(8, br.byte_idx());
    assert_eq!(65, br.bits_remaining());
    assert_eq!(0, br.get_bits(1));
    assert_eq!(8, br.byte_idx());
    assert_eq!(64, br.bits_remaining());
    assert_eq!(0, br.get_bits(1));
    assert_eq!(0, br.byte_idx());
    assert_eq!(63, br.bits_remaining());
}

/// `get_bits_triple` uses the one-refill fast path for sums up to and including 56 and the
/// three-`get_bits` fallback above 56; exact values, positions, and a sum larger than one
/// container pin both branches and the 56/57 boundary.
#[test]
fn reversed_get_bits_triple_path_boundaries() {
    use crate::bit_io::BitReaderReversed;

    let data: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];

    // Sum 12 (<= 56) takes the fast path: one refill advances the byte window.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!((7, 7, 13), br.get_bits_triple(3, 4, 5));
    assert_eq!(7, br.byte_idx());
    assert_eq!(108, br.bits_remaining());

    // Exactly 56: still the fast path, all 56 bits from the refreshed window.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!((978_396, 834_474, 39_304), br.get_bits_triple(20, 20, 16));
    assert_eq!(7, br.byte_idx());
    assert_eq!(64, br.bits_remaining());

    // Neighbor above: sum 57 takes the fallback, whose refill happens mid-sequence.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(0xFF, br.get_bits(8));
    assert_eq!((978_396, 834_474, 78_608), br.get_bits_triple(20, 20, 17));
    assert_eq!(2, br.byte_idx());
    assert_eq!(63, br.bits_remaining());

    // Sum 70 (> one 64-bit container) must go through three refilling `get_bits` calls.
    let mut br = BitReaderReversed::new(&data);
    assert_eq!(
        (1_073_461_107, 196_782_488, 541),
        br.get_bits_triple(30, 30, 10)
    );
    assert_eq!(1, br.byte_idx());
    assert_eq!(58, br.bits_remaining());
}

/// `consume` adds exactly `n` to the consumed count; the next read observes the skipped bits and
/// the remaining-bit count drops by exactly `n`.
#[test]
fn reversed_consume_adds_exact_bit_count() {
    use crate::bit_io::BitReaderReversed;

    let data: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    let mut br = BitReaderReversed::new(&data);

    assert_eq!(0x7, br.get_bits(3));
    assert_eq!(125, br.bits_remaining());
    assert_eq!(8, br.byte_idx());

    br.consume(5);
    assert_eq!(120, br.bits_remaining());
    assert_eq!(8, br.byte_idx());

    assert_eq!(0xE, br.get_bits(4));
    assert_eq!(116, br.bits_remaining());
    assert_eq!(8, br.byte_idx());
}
