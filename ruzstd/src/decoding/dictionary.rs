use alloc::vec::Vec;
use core::convert::TryInto;

use crate::decoding::errors::DictionaryDecodeError;
use crate::decoding::scratch::FSEScratch;
use crate::decoding::scratch::HuffmanScratch;

/// Zstandard includes support for "raw content" dictionaries, that store bytes optionally used
/// during sequence execution.
///
/// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#dictionary-format>
pub struct Dictionary {
    /// A 4 byte value used by decoders to check if they can use
    /// the correct dictionary. This value must not be zero.
    pub id: u32,
    /// A dictionary can contain an entropy table, either FSE or
    /// Huffman.
    pub fse: FSEScratch,
    /// A dictionary can contain an entropy table, either FSE or
    /// Huffman.
    pub huf: HuffmanScratch,
    /// The content of a dictionary acts as a "past" in front of data
    /// to compress or decompress,
    /// so it can be referenced in sequence commands.
    /// As long as the amount of data decoded from this frame is less than or
    /// equal to Window_Size, sequence commands may specify offsets longer than
    /// the total length of decoded output so far to reference back to the
    /// dictionary, even parts of the dictionary with offsets larger than Window_Size.
    /// After the total output has surpassed Window_Size however,
    /// this is no longer allowed and the dictionary is no longer accessible
    pub dict_content: Vec<u8>,
    /// The 3 most recent offsets are stored so that they can be used
    /// during sequence execution, see
    /// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#repeat-offsets>
    /// for more.
    pub offset_hist: [u32; 3],
}

/// This 4 byte (little endian) magic number refers to the start of a dictionary
pub const MAGIC_NUM: [u8; 4] = [0x37, 0xA4, 0x30, 0xEC];

impl Dictionary {
    /// A raw-content dictionary: the bytes as the window's prefix, no entropy tables, id zero.
    ///
    /// The format's other shape. `ZSTD_DCtx_loadDictionary` treats a file without the magic this
    /// way, and it is what a builder that is not the reference's produces - this crate's own
    /// `--train` among them. Constructing it needs the scratch types, which are crate-private, so
    /// the constructor lives here rather than at the call site.
    pub fn from_raw_content(content: alloc::vec::Vec<u8>) -> Dictionary {
        Dictionary {
            id: 0,
            fse: FSEScratch::new(),
            huf: HuffmanScratch::new(),
            dict_content: content,
            // `ZSTD_createDDict` keeps the format's default history for a content-only dictionary,
            // so a frame's first sequence prices its repeats against these three.
            offset_hist: [1, 4, 8],
        }
    }
    /// Parses the dictionary from `raw` and set the tables
    /// it returns the dict_id for checking with the frame's `dict_id``
    pub fn decode_dict(raw: &[u8]) -> Result<Dictionary, DictionaryDecodeError> {
        if raw.len() < 8 {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }

        let mut new_dict = Dictionary {
            id: 0,
            fse: FSEScratch::new(),
            huf: HuffmanScratch::new(),
            dict_content: Vec::new(),
            offset_hist: [2, 4, 8],
        };

        let magic_num: [u8; 4] = raw[..4].try_into().expect("optimized away");
        if magic_num != MAGIC_NUM {
            return Err(DictionaryDecodeError::BadMagicNum { got: magic_num });
        }

        let dict_id = raw[4..8].try_into().expect("optimized away");
        let dict_id = u32::from_le_bytes(dict_id);
        new_dict.id = dict_id;

        let raw_tables = &raw[8..];

        let huf_size = new_dict.huf.table.build_decoder(raw_tables)?;

        if raw_tables.len() < huf_size as usize {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }
        let raw_tables = &raw_tables[huf_size as usize..];

        let of_size = new_dict.fse.offsets.build_decoder(
            raw_tables,
            crate::decoding::sequence_section_decoder::OF_MAX_LOG,
        )?;

        if raw_tables.len() < of_size {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }
        let raw_tables = &raw_tables[of_size..];

        let ml_size = new_dict.fse.match_lengths.build_decoder(
            raw_tables,
            crate::decoding::sequence_section_decoder::ML_MAX_LOG,
        )?;

        if raw_tables.len() < ml_size {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }
        let raw_tables = &raw_tables[ml_size..];

        let ll_size = new_dict.fse.literal_lengths.build_decoder(
            raw_tables,
            crate::decoding::sequence_section_decoder::LL_MAX_LOG,
        )?;

        if raw_tables.len() < ll_size {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }
        let raw_tables = &raw_tables[ll_size..];

        if raw_tables.len() < 12 {
            return Err(DictionaryDecodeError::NotEnoughBytes);
        }
        let offset1 = raw_tables[0..4].try_into().expect("optimized away");
        let offset1 = u32::from_le_bytes(offset1);

        let offset2 = raw_tables[4..8].try_into().expect("optimized away");
        let offset2 = u32::from_le_bytes(offset2);

        let offset3 = raw_tables[8..12].try_into().expect("optimized away");
        let offset3 = u32::from_le_bytes(offset3);

        // `ZSTD_loadDEntropy` refuses a dictionary whose repeat offsets point outside its content,
        // and refusing them matters: a zero here makes the first sequence copy from offset zero,
        // which reads the byte being written. The reference's `tests/invalidDictionaries.c` carries
        // such a dictionary precisely so that this stays checked.
        let content_size = raw_tables.len() - 12;
        for (index, &offset) in [offset1, offset2, offset3].iter().enumerate() {
            if offset == 0 || offset as usize > content_size {
                return Err(DictionaryDecodeError::InvalidRepCode {
                    index,
                    got: offset,
                    content_size,
                });
            }
        }

        new_dict.offset_hist[0] = offset1;
        new_dict.offset_hist[1] = offset2;
        new_dict.offset_hist[2] = offset3;

        let raw_content = &raw_tables[12..];
        new_dict.dict_content.extend(raw_content);

        Ok(new_dict)
    }
}

#[test]
fn truncated_dictionary() {
    use alloc::vec;

    // Fewer than eight bytes: not even the magic number and the id fit. This test used to call
    // `decode_dict` and drop the result, which is why thirty-five mutations of its own fixture
    // bytes survived - a test that asserts nothing cannot fail, whatever the code does.
    let raw = [0x37u8, 0xA4, 0x30, 0xEC];
    assert!(
        matches!(
            Dictionary::decode_dict(&raw),
            Err(DictionaryDecodeError::NotEnoughBytes)
        ),
        "четырёх байт мало даже для магии и идентификатора"
    );

    // Enough bytes for the id, but the magic number belongs to something else: the first byte is
    // flipped and the rest of the window is the real magic, so only the comparison can refuse it.
    let mut bad_magic = raw.to_vec();
    bad_magic[0] = 0x00;
    bad_magic.extend_from_slice(&[0x01, 0x21, 0x23, 0x47]);
    assert!(
        matches!(
            Dictionary::decode_dict(&bad_magic),
            Err(DictionaryDecodeError::BadMagicNum { .. })
        ),
        "чужая магия обязана отвергаться"
    );

    // Valid magic, non-zero id, entropy tables known to parse - but three bytes short of the
    // twelve that the three offset-history words need.
    let mut raw = vec![0u8; 8];
    raw[0] = 0x37;
    raw[1] = 0xA4;
    raw[2] = 0x30;
    raw[3] = 0xEC;
    raw[4] = 0x01;
    raw[5] = 0x21;
    raw[6] = 0x23;
    raw[7] = 0x47;

    let raw_tables = [
        54, 16, 192, 155, 4, 0, 207, 59, 239, 121, 158, 116, 220, 93, 114, 229, 110, 41, 249, 95,
        165, 255, 83, 202, 254, 68, 74, 159, 63, 161, 100, 151, 137, 21, 184, 183, 189, 100, 235,
        209, 251, 174, 91, 75, 91, 185, 19, 39, 75, 146, 98, 177, 249, 14, 4, 35, 0, 0, 0, 40, 40,
        20, 10, 12, 204, 37, 196, 1, 173, 122, 0, 4, 0, 128, 1, 2, 2, 25, 32, 27, 27, 22, 24, 26,
        18, 12, 12, 15, 16, 11, 69, 37, 225, 48, 20, 12, 6, 2, 161, 80, 40, 20, 44, 137, 145, 204,
        46, 0, 0, 0, 0, 0, 116, 253, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    raw.extend_from_slice(&raw_tables);

    // Eleven of the twelve offset-history bytes: still one short, and it says so.
    raw.extend_from_slice(&[3, 0, 0, 0, 10, 0, 0, 0, 0xEF, 0, 0]);
    assert!(
        matches!(
            Dictionary::decode_dict(&raw),
            Err(DictionaryDecodeError::NotEnoughBytes)
        ),
        "одиннадцати байт истории мало"
    );

    // The twelfth byte completes the twelve, and there is nothing after them. That is not a
    // dictionary: the reference's `ZSTD_loadDEntropy` requires every repeat offset to be in
    // `1..=dictContentSize`, so with no content no offset can be valid. This test used to assert
    // that such a dictionary parsed, with offsets `[3, 10, 0xABCDEF]` pointing past an empty
    // content section - the check was missing, and the fixture was written to match the reader
    // rather than the format.
    raw.push(0);
    assert!(
        matches!(
            Dictionary::decode_dict(&raw),
            Err(DictionaryDecodeError::InvalidRepCode {
                index: 0,
                got: 3,
                content_size: 0
            })
        ),
        "словарь без содержимого не может нести смещения"
    );

    // With content behind the history the same bytes parse, and the three words come back in order.
    // The third is written `0xEF, 0, 0, 0`: a reader that took it big-endian would return
    // `0xEF000000`, which fails the comparison and would be refused by the range check first.
    // The history words start twelve bytes before the end of the tables-plus-history block.
    let history_start = raw.len() - 12;
    raw.extend_from_slice(&[0u8; 300]);
    let dict = Dictionary::decode_dict(&raw).expect("словарь с содержимым");
    assert_eq!(0x4723_2101, dict.id, "идентификатор из байт 4..8");
    assert_eq!(
        [3, 10, 0xEF],
        dict.offset_hist,
        "история смещений идёт в порядке слов"
    );
    assert_eq!(
        300,
        dict.dict_content.len(),
        "содержимое — всё после истории"
    );
    assert!(
        dict.dict_content.iter().all(|&b| b == 0),
        "содержимое обязано быть ровно теми байтами, что после истории"
    );

    // Exactly at the end of the content is still inside it: the format allows `1..=dictContentSize`.
    // A `>` mutated to `>=` would reject this equal boundary even though the offset names the last
    // byte of the prefix, so the accepted result and the restored history pin the inclusive side.
    let mut at_end = raw.clone();
    at_end[history_start..history_start + 4].copy_from_slice(&300u32.to_le_bytes());
    let dict =
        Dictionary::decode_dict(&at_end).expect("смещение ровно в размер содержимого допустимо");
    assert_eq!(
        [300, 10, 0xEF],
        dict.offset_hist,
        "граничное смещение возвращается как есть"
    );
    assert_eq!(300, dict.dict_content.len(), "содержимое не обрезано");

    // An offset one past the end of the content is refused on its own, and the error names the word
    // and the size, so the failure says which of the three is wrong.
    let mut too_far = raw.clone();
    too_far[history_start..history_start + 4].copy_from_slice(&301u32.to_le_bytes());
    assert!(
        matches!(
            Dictionary::decode_dict(&too_far),
            Err(DictionaryDecodeError::InvalidRepCode {
                index: 0,
                got: 301,
                content_size: 300
            })
        ),
        "смещение на байт дальше содержимого обязано отвергаться"
    );
}

/// The four table-size guards of `decode_dict` compared at their exact byte boundaries.
///
/// The fixture's known tables are 55 bytes (Huffman), 16 (offsets FSE), 41 (match-length FSE) and
/// 18 (literal-length FSE). `build_decoder` reports the exact number of bytes it consumed, so the
/// input cut at each cumulative total leaves `raw_tables.len() == size` at the guard that follows:
/// at 55, 71, 112 and 130. The first three must still reach the next decoder and report *its*
/// error, not `NotEnoughBytes`: a guard that uses `<=` or `==` stops at the equality and returns
/// `NotEnoughBytes` instead. The byte on each side of every boundary is pinned as well, so the
/// truncation errors and the inclusive end are golden rather than merely "some error".
#[test]
fn dictionary_table_boundaries_are_golden() {
    use crate::bit_io::GetBitsError;
    use crate::decoding::errors::{FSETableError, HuffmanTableError};
    use alloc::vec::Vec;

    const TABLES: [u8; 130] = [
        54, 16, 192, 155, 4, 0, 207, 59, 239, 121, 158, 116, 220, 93, 114, 229, 110, 41, 249, 95,
        165, 255, 83, 202, 254, 68, 74, 159, 63, 161, 100, 151, 137, 21, 184, 183, 189, 100, 235,
        209, 251, 174, 91, 75, 91, 185, 19, 39, 75, 146, 98, 177, 249, 14, 4, 35, 0, 0, 0, 40, 40,
        20, 10, 12, 204, 37, 196, 1, 173, 122, 0, 4, 0, 128, 1, 2, 2, 25, 32, 27, 27, 22, 24, 26,
        18, 12, 12, 15, 16, 11, 69, 37, 225, 48, 20, 12, 6, 2, 161, 80, 40, 20, 44, 137, 145, 204,
        46, 0, 0, 0, 0, 0, 116, 253, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    let decode = |tables_len: usize| -> Result<Dictionary, DictionaryDecodeError> {
        let mut raw: Vec<u8> = Vec::from([0x37, 0xA4, 0x30, 0xEC, 0x01, 0x21, 0x23, 0x47]);
        let tables = tables_len.min(TABLES.len());
        raw.extend_from_slice(&TABLES[..tables]);
        raw.resize(raw.len() + (tables_len - tables), 0);
        Dictionary::decode_dict(&raw)
    };

    macro_rules! got_bits {
        ($len:expr, $wanted:expr, $left:expr) => {
            assert!(
                matches!(
                    decode($len),
                    Err(DictionaryDecodeError::FSETableError(
                        FSETableError::GetBitsError(GetBitsError::NotEnoughRemainingBits {
                            requested,
                            remaining
                        })
                    )) if requested == $wanted && remaining == $left
                ),
                "cut {} must report GetBits({}, {})",
                $len,
                $wanted,
                $left
            )
        };
    }

    // 54: one byte short of the Huffman table (header 54 asks for 54 weight bytes, 53 present).
    assert!(matches!(
        decode(54),
        Err(DictionaryDecodeError::HuffmanTableError(
            HuffmanTableError::NotEnoughBytesForWeights {
                got_bytes: 53,
                expected_bytes: 54
            }
        ))
    ));
    // 55: exact end of Huffman; the offsets table sees zero bytes. `NotEnoughBytes` instead of
    // this FSE error means the equality guard fired.
    got_bits!(55, 4, 0);
    // 56: one byte past Huffman; the offsets table has a header nibble and nothing to finish with.
    got_bits!(56, 9, 4);

    // 70/71/72: one byte short of offsets, exact end of offsets, one byte past offsets.
    got_bits!(70, 2, 1);
    got_bits!(71, 4, 0);
    got_bits!(72, 10, 4);

    // 111/112/113: one byte short of match lengths, exact end, one byte past.
    got_bits!(111, 3, 2);
    got_bits!(112, 4, 0);
    got_bits!(113, 10, 4);

    // 129/130/131: one byte short of literal lengths, exact end, one byte past. At 130 the literal
    // table consumes the remainder and the next guard (twelve history bytes) is the one that
    // reports NotEnoughBytes; at 131 one byte of history is present, still short of twelve.
    got_bits!(129, 3, 1);
    assert!(
        matches!(decode(130), Err(DictionaryDecodeError::NotEnoughBytes)),
        "exact end of all four tables leaves no room for the twelve history bytes"
    );
    assert!(
        matches!(decode(131), Err(DictionaryDecodeError::NotEnoughBytes)),
        "one history byte is still short of the twelve"
    );
}
