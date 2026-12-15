//! Utilities and representations for a frame header.
use crate::bit_io::BitWriter;
use crate::common::MAGIC_NUM;
use crate::encoding::util::{find_min_size, minify_val};
use alloc::vec::Vec;

/// A header for a single Zstandard frame.
///
/// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#frame_header>
#[derive(Debug)]
pub struct FrameHeader {
    /// Optionally, the original (uncompressed) size of the data within the frame in bytes.
    /// If not present, `window_size` must be set.
    pub frame_content_size: Option<u64>,
    /// If set to true, data must be regenerated within a single
    /// continuous memory segment.
    pub single_segment: bool,
    /// If set to true, a 32 bit content checksum will be present
    /// at the end of the frame.
    pub content_checksum: bool,
    /// If a dictionary ID is provided, the ID of that dictionary.
    pub dictionary_id: Option<u64>,
    /// The minimum memory buffer required to compress a frame. If not present,
    /// `single_segment` will be set to true. If present, this value must be greater than 1KB
    /// and less than 3.75TB. Encoders should not generate a frame that requires a window size larger than
    /// 8mb.
    pub window_size: Option<u64>,
}

impl FrameHeader {
    /// Writes the serialized frame header into the provided buffer.
    ///
    /// The returned header *does include* a frame header descriptor.
    pub fn serialize(self, output: &mut Vec<u8>) {
        vprintln!("Serializing frame with header: {self:?}");
        // https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#frame_header
        // Magic Number:
        output.extend_from_slice(&MAGIC_NUM.to_le_bytes());

        // `Frame_Header_Descriptor`:
        output.push(self.descriptor());

        // `Window_Descriptor`
        // https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#window_descriptor
        //
        // The format states `windowSize = (1 << (10 + exponent)) + mantissa * (1 << (7 + exponent))`,
        // and the reference writes `(windowLog - ZSTD_WINDOWLOG_ABSOLUTEMIN) << 3` - exponent only,
        // mantissa always zero, because its window is always a power of two
        // (`ZSTD_writeFrameHeader`, zstd_compress.c). This port rounded up to the next power of two
        // too, but turned anything at or below 1 KiB into exponent 1, which declares 2 KiB where the
        // reference declares 1024 with `0x00`. Measured on `--size-hint` 1024: the reference's
        // descriptor byte is `0x00`, this port's was `0x38` for every window below 128 KiB.
        if !self.single_segment {
            if let Some(window_size) = self.window_size {
                // 1 KiB is the format's floor, so a smaller window is declared as the floor rather
                // than as something the decoder cannot rely on.
                let log = window_size.next_power_of_two().ilog2().max(10);
                output.push(((log - 10) << 3) as u8);
            }
        }

        if let Some(id) = self.dictionary_id {
            output.extend(minify_val(id));
        }

        if let (Some(frame_content_size), Some(width)) =
            (self.frame_content_size, self.fcs_field_size())
        {
            output.extend(fcs_bytes(frame_content_size, width));
        }
    }

    /// How many bytes the content-size field takes, or `None` when there is no field to write.
    ///
    /// The width depends on `single_segment`, and getting that wrong made our own decoder reject
    /// our own frames: with `single_segment = false` the format has no one-byte form - flag 0 means
    /// "field absent" - so a source under 256 bytes needs the four-byte form. Writing one byte
    /// there left the decoder reading a block header where the size was, and it reported
    /// `UnexpectedEof` on a frame this encoder had just produced.
    fn fcs_field_size(&self) -> Option<usize> {
        let size = self.frame_content_size?;
        // The reference's `fcsCode`: one bit per threshold, so the widths are 1, 2, 4 and 8 bytes.
        // The thresholds are its own, `256`, `65536 + 256` and `0xFFFFFFFF` - note the second one is
        // 256 higher than the smallest size a two-byte field could carry, because that form stores
        // the value minus 256. Choosing the width by "smallest that fits" instead differed from the
        // reference for every source between 65 536 and 65 791 bytes.
        let code = usize::from(size >= 256)
            + usize::from(size >= 65536 + 256)
            + usize::from(size >= 0xFFFF_FFFF);
        let width = [1usize, 2, 4, 8][code];
        // Without `single_segment` the format has no one-byte form - flag 0 means "absent" - so a
        // caller that sets a content size on a single-segment frame is the only one that can use
        // it. Kept as a guard rather than an assumption: writing one byte where the decoder expects
        // none left the decoder eating a block header, which is how this was found.
        Some(if self.single_segment || width != 1 {
            width
        } else {
            4
        })
    }

    /// Generate a serialized frame header descriptor for the frame header.
    ///
    /// https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#frame_header_descriptor
    fn descriptor(&self) -> u8 {
        let mut bw = BitWriter::new();
        // A frame header starts with a frame header descriptor.
        // It describes what other fields are present
        // https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#frame_header_descriptor
        // Writing the frame header descriptor:
        // `Frame_Content_Size_flag`:
        // The Frame_Content_Size_flag specifies if
        // the Frame_Content_Size field is provided within the header.
        // TODO: The Frame_Content_Size field isn't set at all, we should prefer to include it always.
        // If the `Single_Segment_flag` is set and this value is zero,
        // the size of the FCS field is 1 byte.
        // Otherwise, the FCS field is omitted.
        // | Value | Size of field (Bytes)
        // | 0     | 0 or 1
        // | 1     | 2
        // | 2     | 4
        // | 3     | 8

        // `Dictionary_ID_flag`:
        if let Some(id) = self.dictionary_id {
            let flag_value: u8 = match find_min_size(id) {
                0 => 0,
                1 => 1,
                2 => 2,
                4 => 3,
                _ => panic!(),
            };
            bw.write_bits(flag_value, 2);
        } else {
            // A `Dictionary_ID` was not provided
            bw.write_bits(0u8, 2);
        }

        // `Content_Checksum_flag`:
        if self.content_checksum {
            bw.write_bits(1u8, 1);
        } else {
            bw.write_bits(0u8, 1);
        }

        // `Reserved_bit`:
        // This value must be zero
        bw.write_bits(0u8, 1);

        // `Unused_bit`:
        // An encoder compliant with this spec must set this bit to zero
        bw.write_bits(0u8, 1);

        // `Single_Segment_flag`:
        // If this flag is set, data must be regenerated within a single continuous memory segment,
        // and the `Frame_Content_Size` field must be present in the header.
        // If this flag is not set, the `Window_Descriptor` field must be present in the frame header.
        if self.single_segment {
            assert!(self.frame_content_size.is_some(), "if the `single_segment` flag is set to true, then a frame content size must be provided");
            bw.write_bits(1u8, 1);
        } else {
            assert!(
                self.window_size.is_some(),
                "if the `single_segment` flag is set to false, then a window size must be provided"
            );
            bw.write_bits(0u8, 1);
        }

        if let Some(field_size) = self.fcs_field_size() {
            // `Frame_Content_Size_flag` names the width, it is not the width: 1, 2, 4 and 8
            // bytes are flags 0, 1, 2 and 3. Writing the width itself put 8 into a two-bit
            // field, so a frame for content of 4 GiB or more hit the catch-all and panicked -
            // `find_min_size` returns 8 there and no arm matched it.
            let flag_value: u8 = match field_size {
                1 => 0,
                2 => 1,
                4 => 2,
                8 => 3,
                _ => panic!(),
            };

            bw.write_bits(flag_value, 2);
        } else {
            // `Frame_Content_Size` was not provided
            bw.write_bits(0u8, 2);
        }

        bw.dump()[0]
    }
}

/// Identical to [`minify_val`], but it implements the following edge case:
///
/// > When FCS_Field_Size is 1, 4 or 8 bytes, the value is read directly. When FCS_Field_Size is 2, the offset of 256 is added.
///
/// https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#frame_content_size
fn fcs_bytes(val: u64, width: usize) -> Vec<u8> {
    let mut val = val;
    if width == 2 {
        val -= 256;
    }
    val.to_le_bytes()[0..width].to_vec()
}

#[cfg(test)]
mod tests {
    use super::FrameHeader;
    use crate::decoding::frame::{read_frame_header, FrameDescriptor};
    use alloc::vec::Vec;

    #[test]
    fn frame_header_descriptor_decode() {
        let header = FrameHeader {
            frame_content_size: Some(1),
            single_segment: true,
            content_checksum: false,
            dictionary_id: None,
            window_size: None,
        };
        let descriptor = header.descriptor();
        let decoded_descriptor = FrameDescriptor(descriptor);
        assert_eq!(decoded_descriptor.frame_content_size_bytes().unwrap(), 1);
        assert!(!decoded_descriptor.content_checksum_flag());
        assert_eq!(decoded_descriptor.dictionary_id_bytes().unwrap(), 0);
    }

    #[test]
    fn frame_header_decode() {
        let header = FrameHeader {
            frame_content_size: Some(1),
            single_segment: true,
            content_checksum: false,
            dictionary_id: None,
            window_size: None,
        };

        let mut serialized_header = Vec::new();
        header.serialize(&mut serialized_header);
        let parsed_header = read_frame_header(serialized_header.as_slice()).unwrap().0;
        assert!(parsed_header.dictionary_id().is_none());
        assert_eq!(parsed_header.frame_content_size(), 1);
    }

    #[test]
    #[should_panic]
    fn catches_single_segment_no_fcs() {
        let header = FrameHeader {
            frame_content_size: None,
            single_segment: true,
            content_checksum: false,
            dictionary_id: None,
            window_size: Some(1),
        };

        let mut serialized_header = Vec::new();
        header.serialize(&mut serialized_header);
    }

    #[test]
    #[should_panic]
    fn catches_single_segment_no_winsize() {
        let header = FrameHeader {
            frame_content_size: Some(7),
            single_segment: false,
            content_checksum: false,
            dictionary_id: None,
            window_size: None,
        };

        let mut serialized_header = Vec::new();
        header.serialize(&mut serialized_header);
    }

    /// The FCS width thresholds are the reference's own: `256`, `65536 + 256` and
    /// `0xFFFFFFFF`. The middle one is not the smallest two-byte value: `single_segment`
    /// frames of 65 536 through 65 791 bytes still use the two-byte form, which stores
    /// `value - 256`, and only 65 792 switches to four bytes. A round trip cannot see a
    /// wrong threshold by itself, because the writer and the descriptor both follow the
    /// same width; the golden bytes pin the descriptor flag and the field length.
    #[test]
    fn fcs_width_boundaries_use_the_reference_thresholds() {
        use super::FrameHeader;
        use alloc::vec::Vec;

        // (content size, descriptor byte, content-size field bytes)
        let cases: [(u64, u8, &[u8]); 6] = [
            // One below and at the mutated `65536 - 256` boundary: both are two-byte.
            (65_279, 0x60, &[0xFF, 0xFD]),
            (65_280, 0x60, &[0x00, 0xFE]),
            // The reference's real boundary is 65 536 + 256 = 65 792.
            (65_536, 0x60, &[0x00, 0xFF]),
            (65_791, 0x60, &[0xFF, 0xFF]),
            (65_792, 0xA0, &[0x00, 0x01, 0x01, 0x00]),
            // The eight-byte form starts at 0xFFFFFFFF; one below stays four bytes.
            (0xFFFF_FFFE, 0xA0, &[0xFE, 0xFF, 0xFF, 0xFF]),
        ];

        for (size, descriptor, fcs) in cases {
            let header = FrameHeader {
                frame_content_size: Some(size),
                single_segment: true,
                content_checksum: false,
                dictionary_id: None,
                window_size: None,
            };
            let mut encoded = Vec::new();
            header.serialize(&mut encoded);
            let mut expected = Vec::new();
            expected.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, descriptor]);
            expected.extend_from_slice(fcs);
            assert_eq!(expected, encoded, "size {size}: байты заголовка");
        }
    }

    /// Every field the header writes, read back by the parser that consumes it.
    ///
    /// The two existing tests cover one combination - single segment, no checksum, no dictionary,
    /// content size 1 - and leave the rest of `descriptor` and `serialize` asserted by nothing.
    /// Sixteen mutations survived there: the checksum bit, the single-segment bit, all three
    /// dictionary-id widths, all four content-size widths, and the window exponent arithmetic.
    ///
    /// The expected bytes below are measured, not derived by hand: they are what this encoder
    /// produces, and the assertions are on the fields the parser reconstructs, plus the encoded
    /// length, so a wrong width shows up even where the value happens to survive it.
    #[test]
    fn every_header_field_survives_a_round_trip_through_the_parser() {
        use super::FrameHeader;
        use crate::decoding::frame::read_frame_header;
        use alloc::vec::Vec;

        // (label, header, expected bytes, expected used length)
        let cases: Vec<(&str, FrameHeader, &[u8], u8)> = alloc::vec![
            // Content size 1 fits in the descriptor alone: single segment, so the window equals
            // the content size and no window descriptor byte is written.
            (
                "single segment, size 1",
                FrameHeader {
                    frame_content_size: Some(1),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x01],
                6,
            ),
            // The checksum flag is bit 2 of the descriptor: 0x20 becomes 0x24.
            (
                "single segment, size 255, checksum",
                FrameHeader {
                    frame_content_size: Some(255),
                    single_segment: true,
                    content_checksum: true,
                    dictionary_id: None,
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x24, 0xFF],
                6,
            ),
            // 256 needs the two-byte form, and that form stores `value - 256`: 0x0000.
            (
                "single segment, size 256, two-byte form",
                FrameHeader {
                    frame_content_size: Some(256),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x60, 0x00, 0x00],
                7,
            ),
            (
                "single segment, size 70000, four-byte form",
                FrameHeader {
                    frame_content_size: Some(70_000),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0xA0, 0x70, 0x11, 0x01, 0x00],
                9,
            ),
            // Dictionary id widths: the flag names 1, 2 or 4 bytes, and the id follows whole.
            (
                "dictionary id, one byte",
                FrameHeader {
                    frame_content_size: Some(5),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: Some(0x42),
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x21, 0x42, 0x05],
                7,
            ),
            (
                "dictionary id, two bytes",
                FrameHeader {
                    frame_content_size: Some(5),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: Some(0x1234),
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x22, 0x34, 0x12, 0x05],
                8,
            ),
            (
                "dictionary id, four bytes",
                FrameHeader {
                    frame_content_size: Some(5),
                    single_segment: true,
                    content_checksum: false,
                    dictionary_id: Some(0x1234_5678),
                    window_size: None,
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x23, 0x78, 0x56, 0x34, 0x12, 0x05],
                10,
            ),
            // Window descriptor: exponent in bits 7..3, mantissa always zero - the reference never
            // writes one, because its window is a power of two.
            (
                // The reference writes `(windowLog - 10) << 3` with no mantissa, so a 1 KiB window
                // is exponent 0 - `0x00`. This case used to assert `0x08` (2048) on the reasoning
                // that "1 KiB is the format's minimum, zero would claim less"; zero claims exactly
                // 1024, which is what `--size-hint=1024` produces in the reference.
                "window 1024 is exponent zero",
                FrameHeader {
                    frame_content_size: None,
                    single_segment: false,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: Some(1024),
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00],
                6,
            ),
            (
                "window 4096",
                FrameHeader {
                    frame_content_size: None,
                    single_segment: false,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: Some(4096),
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x10],
                6,
            ),
            // 131072 is exactly 2^17: exponent 7, and the content size rides along.
            (
                "window 131072 and content size",
                FrameHeader {
                    frame_content_size: Some(1000),
                    single_segment: false,
                    content_checksum: false,
                    dictionary_id: None,
                    window_size: Some(131_072),
                },
                &[0x28, 0xB5, 0x2F, 0xFD, 0x40, 0x38, 0xE8, 0x02],
                8,
            ),
        ];

        for (label, header, expected_bytes, expected_used) in cases {
            // `serialize` takes the header by value, so the fields the parser is compared
            // against are copied out first.
            let frame_content_size = header.frame_content_size;
            let dictionary_id = header.dictionary_id;
            let content_checksum = header.content_checksum;
            let single_segment = header.single_segment;
            let window_size = header.window_size;

            let mut encoded: Vec<u8> = Vec::new();
            header.serialize(&mut encoded);
            assert_eq!(
                expected_bytes,
                encoded.as_slice(),
                "{}: байты заголовка",
                label
            );

            let (parsed, used) = read_frame_header(encoded.as_slice())
                .unwrap_or_else(|e| panic!("{}: заголовок обязан читаться, ошибка {:?}", label, e));
            assert_eq!(expected_used, used, "{}: длина заголовка", label);
            // When the field is absent the parser reports 0 rather than nothing: the descriptor
            // already says the size is unknown, and `frame_content_size` has no option type.
            assert_eq!(
                frame_content_size.unwrap_or(0),
                parsed.frame_content_size(),
                "{}: размер содержимого",
                label
            );
            assert_eq!(
                dictionary_id.map(|id| id as u32),
                parsed.dictionary_id(),
                "{}: идентификатор словаря",
                label
            );
            assert_eq!(
                content_checksum,
                parsed.descriptor.content_checksum_flag(),
                "{}: флаг контрольной суммы",
                label
            );
            assert_eq!(
                single_segment,
                parsed.descriptor.single_segment_flag(),
                "{}: флаг одного сегмента",
                label
            );

            // Without a single segment the window comes from the descriptor, and it is rounded up
            // to a power of two because the mantissa is never written. The floor is the format's
            // 1 KiB, not 2 KiB: a 1024-byte window now serializes as exponent zero and parses back
            // as 1024, so a `.max(2048)` here was compensating for the encoder's old rounding.
            let expected_window = if single_segment {
                frame_content_size.unwrap_or(0)
            } else {
                window_size.expect("окно").next_power_of_two().max(1024)
            };
            assert_eq!(
                expected_window,
                parsed.window_size().expect("окно"),
                "{}: окно",
                label
            );
        }
    }
}
