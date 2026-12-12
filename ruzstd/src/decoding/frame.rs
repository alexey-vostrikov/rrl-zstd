use crate::common::{MAGIC_NUM, MAX_WINDOW_SIZE, MIN_WINDOW_SIZE};
use crate::decoding::errors::{
    FrameDescriptorError, FrameFormatError, FrameHeaderError, ReadFrameHeaderError,
};
use crate::io::Read;

/// Which zstd frame format a decoder expects.
///
/// This mirrors the reference's `ZSTD_format_e` / `ZSTD_DCtx_setFormat`, extended with the legacy
/// versions that are recognised by magic:
///
/// * [`FrameFormat::V1`] is the format in the specification, starting with the four-byte magic
///   number `0xFD2FB528`. This is the default, and what [`read_frame_header`] expects.
/// * [`FrameFormat::V07`] through [`FrameFormat::V02`] are the six legacy formats recognised by
///   this crate. Their magic numbers are `0xFD2FB527` down to `0xFD2FB522`, read little-endian
///   exactly like the v1.x magic. A decoder dispatches them to the legacy parser: v0.2, v0.3 and
///   v0.4 decode, and v0.5-v0.7 return
///   [`UnsupportedLegacyVersion`](crate::decoding::errors::FrameDecoderError::UnsupportedLegacyVersion).
/// * [`FrameFormat::Zstd1Magicless`] is the same v1.x frame without those four bytes. The decoder
///   cannot recognise it by itself, so the caller has to say so before the first header. It is
///   the reference's `ZSTD_f_zstd1_magicless`.
///
/// **v0.8 shares the v1.x magic on purpose.** `0xFD2FB528` is both the current format and the
/// last legacy one (v0.8); the two cannot be told apart by magic, and this crate deliberately
/// classifies that number as [`FrameFormat::V1`]. The reference's v0.8 decoder is not needed: the
/// v1.x path reads `frame_v08.zst` byte for byte.
///
/// **v0.1 is not a variant.** Its magic is stored big-endian (`FD 2F B5 1E`) and its frame layout
/// differs; [`detect_format`] recognises it only to return an explicit
/// [`UnsupportedLegacyVersion`](crate::decoding::errors::FrameFormatError::UnsupportedLegacyVersion)
/// rather than the generic bad-magic error.
///
/// **Magicless and legacy do not overlap.** Magicless is a v1.x-only option: every legacy decoder
/// in the reference requires its magic (`zstd_v07.c` returns `prefix_unknown` otherwise), and there
/// is no legacy spelling of the magicless format. The two are therefore reached by different
/// decisions - [`detect_format`] reads a magic, while magicless is selected explicitly with
/// [`FrameDecoder::set_format`](crate::decoding::FrameDecoder::set_format). Legacy bytes handed to a
/// magicless decoder have no magic left to identify them; the reserved bit (bit 3) of the first
/// byte is checked, so a `0xFD` descriptor - v0.1's big-endian magic starts with it - is refused
/// immediately, and the other legacy payloads fail header or block validation instead of decoding.
///
/// A magicless frame is otherwise identical to a normal one, which is why no second header parser
/// is needed: only the first four bytes differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameFormat {
    /// A normal v1.x frame, beginning with the magic number `0xFD2FB528`.
    #[default]
    V1,
    /// The v0.7 legacy format, magic number `0xFD2FB527`.
    V07,
    /// The v0.6 legacy format, magic number `0xFD2FB526`.
    V06,
    /// The v0.5 legacy format, magic number `0xFD2FB525`.
    V05,
    /// The v0.4 legacy format, magic number `0xFD2FB524`.
    V04,
    /// The v0.3 legacy format, magic number `0xFD2FB523`.
    V03,
    /// The v0.2 legacy format, magic number `0xFD2FB522`.
    V02,
    /// A v1.x frame without its four-byte magic number.
    Zstd1Magicless,
}

#[allow(non_upper_case_globals)]
impl FrameFormat {
    /// The pre-legacy spelling of [`FrameFormat::V1`].
    ///
    /// Kept as an associated constant so existing callers that say `FrameFormat::Zstd1` keep
    /// compiling; new code should use [`FrameFormat::V1`].
    pub const Zstd1: Self = Self::V1;

    /// The four-byte magic number of a framed format, as a little-endian `u32`.
    ///
    /// [`FrameFormat::Zstd1Magicless`] has no magic and returns `None`.
    pub const fn magic_number(self) -> Option<u32> {
        match self {
            Self::V1 => Some(MAGIC_NUM),
            Self::V07 => Some(0xFD2F_B527),
            Self::V06 => Some(0xFD2F_B526),
            Self::V05 => Some(0xFD2F_B525),
            Self::V04 => Some(0xFD2F_B524),
            Self::V03 => Some(0xFD2F_B523),
            Self::V02 => Some(0xFD2F_B522),
            Self::Zstd1Magicless => None,
        }
    }

    /// The legacy version number (`2`..=`7`) of a legacy format, or `None` for v1.x and magicless.
    ///
    /// This is the number after `v0.` in the format's name, which is also what
    /// [`UnsupportedLegacyVersion`](crate::decoding::errors::FrameFormatError::UnsupportedLegacyVersion)
    /// reports.
    pub const fn legacy_version(self) -> Option<u8> {
        match self {
            Self::V07 => Some(7),
            Self::V06 => Some(6),
            Self::V05 => Some(5),
            Self::V04 => Some(4),
            Self::V03 => Some(3),
            Self::V02 => Some(2),
            Self::V1 | Self::Zstd1Magicless => None,
        }
    }

    /// Whether this format is one of the six legacy versions.
    pub const fn is_legacy(self) -> bool {
        self.legacy_version().is_some()
    }

    /// Whether the frame starts at its header descriptor, without a magic number.
    pub const fn is_magicless(self) -> bool {
        matches!(self, Self::Zstd1Magicless)
    }
}

/// The first and last magic numbers of a skippable frame, inclusive (`ZSTD_getFrameHeader`).
pub const SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;
/// The last skippable magic number.
pub const SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

/// Identify the frame format from its first four bytes.
///
/// The six legacy magics and the v1.x magic are all little-endian, so one `u32::from_le_bytes`
/// covers them without a special case. The decisions are ordered deliberately:
///
/// 1. A skippable frame is not a version at all; it is reported as
///    [`FrameFormatError::SkippableFrame`] so the caller can discard its payload first.
/// 2. v0.1 is recognised but refused: its on-disk magic is big-endian (`FD 2F B5 1E`), and its
///    layout is outside this crate's scope. The little-endian spelling of the same constant is
///    accepted too, so a caller holding the number rather than the bytes gets the same answer.
/// 3. The seven framed magics map through a table: v0.7 through v0.2 and v1.x (which is also
///    v0.8's magic by design - see [`FrameFormat`]).
/// 4. Anything else is [`FrameFormatError::NotZstd`]: it is not a zstd frame and must not be
///    handed to a legacy parser.
///
/// Fewer than four bytes cannot contain a magic and are reported as
/// [`FrameFormatError::TooShort`].
pub fn detect_format(src: &[u8]) -> Result<FrameFormat, FrameFormatError> {
    if src.len() < 4 {
        return Err(FrameFormatError::TooShort { got: src.len() });
    }
    let bytes = [src[0], src[1], src[2], src[3]];
    let magic_number = u32::from_le_bytes(bytes);

    // Skippable frames belong to no version and are cut off before the version table.
    if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&magic_number) {
        return Err(FrameFormatError::SkippableFrame { magic_number });
    }

    // v0.1 is big-endian on the wire. Check the actual bytes first, then the same value written
    // little-endian, which is how the constant appears in the reference and in the task's table.
    if bytes == [0xFD, 0x2F, 0xB5, 0x1E] || magic_number == 0xFD2F_B51E {
        return Err(FrameFormatError::UnsupportedLegacyVersion { version: 1 });
    }

    match magic_number {
        MAGIC_NUM => Ok(FrameFormat::V1),
        0xFD2F_B527 => Ok(FrameFormat::V07),
        0xFD2F_B526 => Ok(FrameFormat::V06),
        0xFD2F_B525 => Ok(FrameFormat::V05),
        0xFD2F_B524 => Ok(FrameFormat::V04),
        0xFD2F_B523 => Ok(FrameFormat::V03),
        0xFD2F_B522 => Ok(FrameFormat::V02),
        _ => Err(FrameFormatError::NotZstd { magic_number }),
    }
}

/// Read a single serialized frame from the reader and return a tuple containing the parsed frame and the number of bytes read.
///
/// Expects a normal zstd frame (with its magic number). Use [`read_frame_header_with_format`] for a
/// magicless frame; [`FrameDecoder::set_format`](crate::decoding::FrameDecoder::set_format) selects
/// the format on a decoder.
pub fn read_frame_header(r: impl Read) -> Result<(FrameHeader, u8), ReadFrameHeaderError> {
    read_frame_header_with_format(r, FrameFormat::V1)
}

/// Read a frame header in the given format.
///
/// The only difference between the two formats is the four-byte magic number at the start. In
/// [`FrameFormat::Zstd1Magicless`] the first byte read is the frame header descriptor, and the
/// returned byte count starts at one rather than five: the magic number is not part of the frame.
/// Skippable frames are only recognised by their magic number, so they cannot appear in a
/// magicless stream - the reference's `ZSTD_getFrameHeader_advanced` makes the same choice.
pub(crate) fn read_frame_header_with_format(
    mut r: impl Read,
    format: FrameFormat,
) -> Result<(FrameHeader, u8), ReadFrameHeaderError> {
    use ReadFrameHeaderError as err;
    let mut buf = [0u8; 4];
    let mut bytes_read = 0;

    if !format.is_magicless() {
        // This is the v1.x/magicless header reader, not the frame decoder: it has a `FrameHeader`
        // spelling only for v1.x. A legacy format is refused by name here, before consuming the
        // magic; `FrameDecoder` dispatches v0.2/v0.3 to `legacy::decode_frame`.
        if let Some(version) = format.legacy_version() {
            return Err(err::UnsupportedLegacyVersion { version });
        }

        r.read_exact(&mut buf).map_err(err::MagicNumberReadError)?;
        bytes_read = 4;

        // The dispatcher: the magic decides which parser the frame goes to. v0.2/v0.3 are decoded
        // by `legacy::decode_frame`; this header reader refuses every legacy magic by name because
        // its result type has no legacy spelling.
        match detect_format(&buf) {
            Ok(FrameFormat::V1) => {}
            Ok(legacy) => {
                let version = legacy
                    .legacy_version()
                    .expect("every non-V1 framed format is legacy");
                return Err(err::UnsupportedLegacyVersion { version });
            }
            Err(FrameFormatError::SkippableFrame { magic_number }) => {
                r.read_exact(&mut buf)
                    .map_err(err::FrameDescriptorReadError)?;
                let skip_size = u32::from_le_bytes(buf);
                return Err(ReadFrameHeaderError::SkipFrame {
                    magic_number,
                    length: skip_size,
                });
            }
            Err(FrameFormatError::UnsupportedLegacyVersion { version }) => {
                return Err(err::UnsupportedLegacyVersion { version });
            }
            Err(FrameFormatError::NotZstd { magic_number }) => {
                return Err(err::BadMagicNumber(magic_number));
            }
            Err(FrameFormatError::TooShort { .. }) => {
                // `detect_format` was given the four bytes just read.
                unreachable!("four magic bytes were read")
            }
        }
    }

    r.read_exact(&mut buf[0..1])
        .map_err(err::FrameDescriptorReadError)?;
    let desc = FrameDescriptor(buf[0]);
    // `zstd_decompress.c:526`: `RETURN_ERROR_IF((fhdByte & 0x08) != 0, ...)`. In magicless mode the
    // first byte is the descriptor, so a legacy magic (`FD 2F ...`) read there has bit 3 set and is
    // rejected here instead of being decoded as a v1.x header.
    if desc.reserved_flag() {
        return Err(err::ReservedBitSet { descriptor: desc.0 });
    }

    bytes_read += 1;

    let mut frame_header = FrameHeader {
        descriptor: FrameDescriptor(desc.0),
        dict_id: None,
        frame_content_size: 0,
        window_descriptor: 0,
    };

    if !desc.single_segment_flag() {
        r.read_exact(&mut buf[0..1])
            .map_err(err::WindowDescriptorReadError)?;
        frame_header.window_descriptor = buf[0];
        bytes_read += 1;
    }

    let dict_id_len = desc.dictionary_id_bytes()? as usize;
    if dict_id_len != 0 {
        let buf = &mut buf[..dict_id_len];
        r.read_exact(buf).map_err(err::DictionaryIdReadError)?;
        bytes_read += dict_id_len;
        let mut dict_id = 0u32;

        #[allow(clippy::needless_range_loop)]
        for i in 0..dict_id_len {
            dict_id += (buf[i] as u32) << (8 * i);
        }
        if dict_id != 0 {
            frame_header.dict_id = Some(dict_id);
        }
    }

    let fcs_len = desc.frame_content_size_bytes()? as usize;
    if fcs_len != 0 {
        let mut fcs_buf = [0u8; 8];
        let fcs_buf = &mut fcs_buf[..fcs_len];
        r.read_exact(fcs_buf)
            .map_err(err::FrameContentSizeReadError)?;
        bytes_read += fcs_len;
        let mut fcs = 0u64;

        #[allow(clippy::needless_range_loop)]
        for i in 0..fcs_len {
            fcs += (fcs_buf[i] as u64) << (8 * i);
        }
        if fcs_len == 2 {
            fcs += 256;
        }
        frame_header.frame_content_size = fcs;
    }

    Ok((frame_header, bytes_read as u8))
}

/// A frame header has a variable size, with a minimum of 2 bytes, and a maximum of 14 bytes.
pub struct FrameHeader {
    pub descriptor: FrameDescriptor,
    /// The `Window_Descriptor` field contains the minimum size of a memory buffer needed to
    /// decompress the entire frame.
    ///
    /// This byte is not included in the frame header when the `Single_Segment_flag` is set.
    ///
    /// Bits 7-3 refer to the `Exponent`, where bits 2-0 refer to the `Mantissa`.
    ///
    /// To determine the size of a window, the following formula can be used:
    /// ```text
    /// windowLog = 10 + Exponent;
    /// windowBase = 1 << windowLog;
    /// windowAdd = (windowBase / 8) * Mantissa;
    /// Window_Size = windowBase + windowAdd;
    /// ```
    /// <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#window_descriptor>
    window_descriptor: u8,
    /// The `Dictionary_ID` field contains the ID of the dictionary to be used to decode the frame.
    /// When this value is not present, it's up to the decoder to know which dictionary to use.
    dict_id: Option<u32>,
    /// The size of the original/uncompressed content.
    frame_content_size: u64,
}

impl FrameHeader {
    /// Read the size of the window from the header or the total frame content size,
    /// whichever is defined, returning the size in bytes.
    pub fn window_size(&self) -> Result<u64, FrameHeaderError> {
        if self.descriptor.single_segment_flag() {
            Ok(self.frame_content_size())
        } else {
            let exp = self.window_descriptor >> 3;
            let mantissa = self.window_descriptor & 0x7;

            let window_log = 10 + u64::from(exp);
            let window_base = 1 << window_log;
            let window_add = (window_base / 8) * u64::from(mantissa);

            let window_size = window_base + window_add;

            if window_size >= MIN_WINDOW_SIZE {
                if window_size < MAX_WINDOW_SIZE {
                    Ok(window_size)
                } else {
                    Err(FrameHeaderError::WindowTooBig { got: window_size })
                }
            } else {
                Err(FrameHeaderError::WindowTooSmall { got: window_size })
            }
        }
    }

    /// The ID (if provided) of the dictionary required to decode this frame.
    pub fn dictionary_id(&self) -> Option<u32> {
        self.dict_id
    }

    /// Obtain the uncompressed size (in bytes) of the frame contents.
    pub fn frame_content_size(&self) -> u64 {
        self.frame_content_size
    }
}

/// The first byte is called the `Frame Header Descriptor`, and it describes what other fields
/// are present.
pub struct FrameDescriptor(pub u8);

impl FrameDescriptor {
    /// Read the `Frame_Content_Size_flag` from the frame header descriptor.
    ///
    /// This is a 2 bit flag, specifying if the `Frame_Content_Size` field is present
    /// within the header. It notates the number of bytes used by `Frame_Content_size`
    ///
    /// When this value is is 0, `FCS_Field_Size` depends on Single_Segment_flag.
    /// If the `Single_Segment_flag` field is set in the frame header descriptor,
    /// the size of the `Frame_Content_Size` field of the header is 1 byte.
    /// Otherwise, `FCS_Field_Size` is 0, and the `Frame_Content_Size` is not provided.
    ///
    /// | Flag Value (decimal) | Size of the `Frame_Content_Size` field in bytes |
    /// | -- | -- |
    /// | 0 | 0 or 1 (see above) |
    /// | 1 | 2 |
    /// | 2 | 4 |
    /// | 3 | 8 |
    pub fn frame_content_size_flag(&self) -> u8 {
        self.0 >> 6
    }

    /// This bit is reserved for some future feature, a compliant decoder **must ensure**
    /// that this value is set to zero.
    ///
    /// The header parser enforces it: a descriptor with this bit set is rejected with
    /// [`ReservedBitSet`](crate::decoding::errors::ReadFrameHeaderError::ReservedBitSet).
    pub fn reserved_flag(&self) -> bool {
        ((self.0 >> 3) & 0x1) == 1
    }

    /// If this flag is set, data must be regenerated within a single continuous memory segment.
    ///
    /// In this case, the `Window_Descriptor` byte is skipped, but `Frame_Content_Size` is present.
    /// The decoder must allocate a memory segment equal to or larger than `Frame_Content_Size`.
    pub fn single_segment_flag(&self) -> bool {
        ((self.0 >> 5) & 0x1) == 1
    }

    /// If this flag is set, a 32 bit `Content_Checksum` will be present at the end of the frame.
    pub fn content_checksum_flag(&self) -> bool {
        ((self.0 >> 2) & 0x1) == 1
    }

    /// This is a two bit flag telling if a dictionary ID is provided within the header. It also
    /// specifies the size of this field
    ///
    /// | Value (Decimal) | `DID_Field_Size` (bytes) |
    /// | -- | -- |
    /// | 0 | 0 |
    /// | 1 | 1 |
    /// | 2 | 2 |
    /// | 3 | 4 |
    pub fn dict_id_flag(&self) -> u8 {
        self.0 & 0x3
    }

    /// Read the size of the `Frame_Content_size` field from the frame header descriptor, returning
    /// the size in bytes.
    /// If this value is zero, then the `Frame_Content_Size` field is not present within the header.
    pub fn frame_content_size_bytes(&self) -> Result<u8, FrameDescriptorError> {
        match self.frame_content_size_flag() {
            0 => {
                if self.single_segment_flag() {
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            1 => Ok(2),
            2 => Ok(4),
            3 => Ok(8),
            other => Err(FrameDescriptorError::InvalidFrameContentSizeFlag { got: other }),
        }
    }

    /// Read the size of the `Dictionary_ID` field from the frame header descriptor, returning the size in bytes.
    /// If this value is zero, then the dictionary id is not present within the header,
    /// and "It's up to the decoder to know which dictionary to use."
    pub fn dictionary_id_bytes(&self) -> Result<u8, FrameDescriptorError> {
        match self.dict_id_flag() {
            0 => Ok(0),
            1 => Ok(1),
            2 => Ok(2),
            3 => Ok(4),
            other => Err(FrameDescriptorError::InvalidFrameContentSizeFlag { got: other }),
        }
    }
}
