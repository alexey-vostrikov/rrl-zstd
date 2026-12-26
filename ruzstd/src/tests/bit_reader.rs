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
