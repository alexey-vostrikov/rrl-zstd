//! Every message the decoder's error types can produce, frozen as text.
//!
//! Why these tests exist at all: `src/decoding/errors.rs` is 1175 lines of `Display` and
//! `Error` impls that no test ever formatted, so 439 of its lines were never executed. Those
//! impls also have no mutation sites - the operator set (relational flips, `0 <-> 1`, `+/-`,
//! `!` deletion, `true <-> false`, `and/or`) has nothing to match inside a `match` that only
//! writes strings. This is therefore the only protection these lines can have.
//!
//! What it protects: the text staying the same. A typo in a message is not a defect here -
//! the strings froze as the crate already renders them, and anyone matching on them relies on
//! them not moving. What it does not protect: whether the message is *right* for the
//! situation, since a test cannot tell a message from its meaning. Said plainly so that a
//! green run is not read as more than it is.
//!
//! `source()` is in the same table because half of `errors.rs` is that method, and a swapped
//! arm there is invisible to `Display`.
#![cfg(feature = "std")]
#![allow(clippy::redundant_closure_call)]

use crate::bit_io::GetBitsError;
use crate::blocks::block::BlockType;
use crate::blocks::literals_section::LiteralsSectionType;
use crate::decoding::errors::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::error::Error as StdError;

fn io() -> crate::io::Error {
    crate::io::Error::from(crate::io::ErrorKind::UnexpectedEof)
}

fn bits() -> GetBitsError {
    GetBitsError::NotEnoughRemainingBits {
        requested: 8,
        remaining: 3,
    }
}

macro_rules! errors {
    ($v:ident; $($label:expr => $e:expr),* $(,)?) => {
        $(
            {
                let e = $e;
                $v.push(($label, format!("{}", e), <_ as StdError>::source(&e).map(|s| s.to_string())));
            }
        )*
    };
}

macro_rules! shown {
    ($v:ident; $($label:expr => $e:expr),* $(,)?) => {
        $(
            {
                let e = $e;
                $v.push(($label, format!("{}", e), None));
            }
        )*
    };
}

/// The observed (label, Display text, source() text) for every variant.
fn observed() -> Vec<(&'static str, String, Option<String>)> {
    let mut v: Vec<(&'static str, String, Option<String>)> = Vec::new();
    errors!(v;
        "FrameDescriptorError::InvalidFrameContentSizeFlag" => FrameDescriptorError::InvalidFrameContentSizeFlag { got: 4 },
        "FrameHeaderError::WindowTooBig" => FrameHeaderError::WindowTooBig { got: 1 << 42 },
        "FrameHeaderError::WindowTooSmall" => FrameHeaderError::WindowTooSmall { got: 512 },
        "FrameHeaderError::FrameDescriptorError" => FrameHeaderError::FrameDescriptorError(FrameDescriptorError::InvalidFrameContentSizeFlag { got: 4 }),
        "FrameHeaderError::DictIdTooSmall" => FrameHeaderError::DictIdTooSmall { got: 2, expected: 4 },
        "FrameHeaderError::MismatchedFrameSize" => FrameHeaderError::MismatchedFrameSize { got: 8, expected: 4 },
        "FrameHeaderError::FrameSizeIsZero" => FrameHeaderError::FrameSizeIsZero,
        "FrameHeaderError::InvalidFrameSize" => FrameHeaderError::InvalidFrameSize { got: 3 },
        "ReadFrameHeaderError::MagicNumberReadError" => ReadFrameHeaderError::MagicNumberReadError(io()),
        "ReadFrameHeaderError::BadMagicNumber" => ReadFrameHeaderError::BadMagicNumber(0xDEAD_BEEF),
        "ReadFrameHeaderError::FrameDescriptorReadError" => ReadFrameHeaderError::FrameDescriptorReadError(io()),
        "ReadFrameHeaderError::InvalidFrameDescriptor" => ReadFrameHeaderError::InvalidFrameDescriptor(FrameDescriptorError::InvalidFrameContentSizeFlag { got: 4 }),
        "ReadFrameHeaderError::WindowDescriptorReadError" => ReadFrameHeaderError::WindowDescriptorReadError(io()),
        "ReadFrameHeaderError::DictionaryIdReadError" => ReadFrameHeaderError::DictionaryIdReadError(io()),
        "ReadFrameHeaderError::FrameContentSizeReadError" => ReadFrameHeaderError::FrameContentSizeReadError(io()),
        "ReadFrameHeaderError::SkipFrame" => ReadFrameHeaderError::SkipFrame { magic_number: 0x184D_2A50, length: 12 },
        "BlockHeaderReadError::ReadError" => BlockHeaderReadError::ReadError(io()),
        "BlockHeaderReadError::FoundReservedBlock" => BlockHeaderReadError::FoundReservedBlock,
        "BlockHeaderReadError::BlockTypeError" => BlockHeaderReadError::BlockTypeError(BlockTypeError::InvalidBlocktypeNumber { num: 3 }),
        "BlockHeaderReadError::BlockSizeError" => BlockHeaderReadError::BlockSizeError(BlockSizeError::BlockSizeTooLarge { size: 200_000 }),
        "BlockTypeError::InvalidBlocktypeNumber" => BlockTypeError::InvalidBlocktypeNumber { num: 5 },
        "BlockSizeError::BlockSizeTooLarge" => BlockSizeError::BlockSizeTooLarge { size: 200_000 },
        "DecompressBlockError::BlockContentReadError" => DecompressBlockError::BlockContentReadError(io()),
        "DecompressBlockError::MalformedSectionHeader" => DecompressBlockError::MalformedSectionHeader { expected_len: 4096, remaining_bytes: 100 },
        "DecompressBlockError::DecompressedSizeTooLarge" => DecompressBlockError::DecompressedSizeTooLarge { max: 131072, at_least: 200_000 },
        "DecompressBlockError::DecompressLiteralsError" => DecompressBlockError::DecompressLiteralsError(DecompressLiteralsError::MissingCompressedSize),
        "DecompressBlockError::LiteralsSectionParseError" => DecompressBlockError::LiteralsSectionParseError(LiteralsSectionParseError::IllegalLiteralSectionType { got: 7 }),
        "DecompressBlockError::SequencesHeaderParseError" => DecompressBlockError::SequencesHeaderParseError(SequencesHeaderParseError::NotEnoughBytes { need_at_least: 1, got: 0 }),
        "DecompressBlockError::DecodeSequenceError" => DecompressBlockError::DecodeSequenceError(DecodeSequenceError::ZeroOffset),
        "DecompressBlockError::ExecuteSequencesError" => DecompressBlockError::ExecuteSequencesError(ExecuteSequencesError::ZeroOffset),
        "DecodeBlockContentError::DecoderStateIsFailed" => DecodeBlockContentError::DecoderStateIsFailed,
        "DecodeBlockContentError::ExpectedHeaderOfPreviousBlock" => DecodeBlockContentError::ExpectedHeaderOfPreviousBlock,
        "DecodeBlockContentError::ReadError" => DecodeBlockContentError::ReadError { step: BlockType::Raw, source: io() },
        "DecodeBlockContentError::DecompressBlockError" => DecodeBlockContentError::DecompressBlockError(DecompressBlockError::DecompressedSizeTooLarge { max: 131072, at_least: 200_000 }),
        "DecodeBufferError::NotEnoughBytesInDictionary" => DecodeBufferError::NotEnoughBytesInDictionary { got: 10, need: 20 },
        "DecodeBufferError::OffsetTooBig" => DecodeBufferError::OffsetTooBig { offset: 100, buf_len: 50 },
        "DictionaryDecodeError::NotEnoughBytes" => DictionaryDecodeError::NotEnoughBytes,
        "DictionaryDecodeError::BadMagicNum" => DictionaryDecodeError::BadMagicNum { got: [0x37, 0xA4, 0x30, 0xEC] },
        "DictionaryDecodeError::FSETableError" => DictionaryDecodeError::FSETableError(FSETableError::AccLogIsZero),
        "DictionaryDecodeError::HuffmanTableError" => DictionaryDecodeError::HuffmanTableError(HuffmanTableError::SourceIsEmpty),
        "FrameDecoderError::ReadFrameHeaderError" => FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::BadMagicNumber(0x1122_3344)),
        "FrameDecoderError::FrameHeaderError" => FrameDecoderError::FrameHeaderError(FrameHeaderError::FrameSizeIsZero),
        "FrameDecoderError::WindowSizeTooBig" => FrameDecoderError::WindowSizeTooBig { requested: 1 << 50, max: 1 << 41 },
        "FrameDecoderError::DictionaryDecodeError" => FrameDecoderError::DictionaryDecodeError(DictionaryDecodeError::NotEnoughBytes),
        "FrameDecoderError::FailedToReadBlockHeader" => FrameDecoderError::FailedToReadBlockHeader(BlockHeaderReadError::FoundReservedBlock),
        "FrameDecoderError::FailedToReadBlockBody" => FrameDecoderError::FailedToReadBlockBody(DecodeBlockContentError::DecoderStateIsFailed),
        "FrameDecoderError::FailedToReadChecksum" => FrameDecoderError::FailedToReadChecksum(io()),
        "FrameDecoderError::NotYetInitialized" => FrameDecoderError::NotYetInitialized,
        "FrameDecoderError::FailedToInitialize" => FrameDecoderError::FailedToInitialize(FrameHeaderError::WindowTooSmall { got: 0 }),
        "FrameDecoderError::FailedToDrainDecodebuffer" => FrameDecoderError::FailedToDrainDecodebuffer(io()),
        "FrameDecoderError::FailedToSkipFrame" => FrameDecoderError::FailedToSkipFrame,
        "FrameDecoderError::TruncatedFrame" => FrameDecoderError::TruncatedFrame,
        "FrameDecoderError::TargetTooSmall" => FrameDecoderError::TargetTooSmall,
        "FrameDecoderError::DictNotProvided" => FrameDecoderError::DictNotProvided { dict_id: 0x1234 },
        "FrameDecoderError::AmbiguousDict" => FrameDecoderError::AmbiguousDict { attached: 2 },
        "DecompressLiteralsError::MissingCompressedSize" => DecompressLiteralsError::MissingCompressedSize,
        "DecompressLiteralsError::MissingNumStreams" => DecompressLiteralsError::MissingNumStreams,
        "DecompressLiteralsError::GetBitsError" => DecompressLiteralsError::GetBitsError(bits()),
        "DecompressLiteralsError::HuffmanTableError" => DecompressLiteralsError::HuffmanTableError(HuffmanTableError::SourceIsEmpty),
        "DecompressLiteralsError::HuffmanDecoderError" => DecompressLiteralsError::HuffmanDecoderError(HuffmanDecoderError::GetBitsError(bits())),
        "DecompressLiteralsError::UninitializedHuffmanTable" => DecompressLiteralsError::UninitializedHuffmanTable,
        "DecompressLiteralsError::MissingBytesForJumpHeader" => DecompressLiteralsError::MissingBytesForJumpHeader { got: 2 },
        "DecompressLiteralsError::MissingBytesForLiterals" => DecompressLiteralsError::MissingBytesForLiterals { got: 3, needed: 10 },
        "DecompressLiteralsError::ExtraPadding" => DecompressLiteralsError::ExtraPadding { skipped_bits: 9 },
        "DecompressLiteralsError::BitstreamReadMismatch" => DecompressLiteralsError::BitstreamReadMismatch { read_til: 10, expected: 12 },
        "DecompressLiteralsError::DecodedLiteralCountMismatch" => DecompressLiteralsError::DecodedLiteralCountMismatch { decoded: 5, expected: 7 },
        "ExecuteSequencesError::DecodebufferError" => ExecuteSequencesError::DecodebufferError(DecodeBufferError::OffsetTooBig { offset: 3, buf_len: 1 }),
        "ExecuteSequencesError::NotEnoughBytesForSequence" => ExecuteSequencesError::NotEnoughBytesForSequence { wanted: 100, have: 50 },
        "ExecuteSequencesError::TooManyBytesGenerated" => ExecuteSequencesError::TooManyBytesGenerated { max: 131072, decoded: 200_000 },
        "ExecuteSequencesError::ZeroOffset" => ExecuteSequencesError::ZeroOffset,
        "DecodeSequenceError::GetBitsError" => DecodeSequenceError::GetBitsError(bits()),
        "DecodeSequenceError::FSEDecoderError" => DecodeSequenceError::FSEDecoderError(FSEDecoderError::TableIsUninitialized),
        "DecodeSequenceError::FSETableError" => DecodeSequenceError::FSETableError(FSETableError::TooManySymbols { got: 300 }),
        "DecodeSequenceError::ExtraPadding" => DecodeSequenceError::ExtraPadding { skipped_bits: 8 },
        "DecodeSequenceError::UnsupportedOffset" => DecodeSequenceError::UnsupportedOffset { offset_code: 40 },
        "DecodeSequenceError::ZeroOffset" => DecodeSequenceError::ZeroOffset,
        "DecodeSequenceError::NotEnoughBytesForNumSequences" => DecodeSequenceError::NotEnoughBytesForNumSequences,
        "DecodeSequenceError::ExtraBits" => DecodeSequenceError::ExtraBits { bits_remaining: 5 },
        "DecodeSequenceError::MissingCompressionMode" => DecodeSequenceError::MissingCompressionMode,
        "DecodeSequenceError::MissingByteForRleLlTable" => DecodeSequenceError::MissingByteForRleLlTable,
        "DecodeSequenceError::MissingByteForRleOfTable" => DecodeSequenceError::MissingByteForRleOfTable,
        "DecodeSequenceError::MissingByteForRleMlTable" => DecodeSequenceError::MissingByteForRleMlTable,
        "LiteralsSectionParseError::IllegalLiteralSectionType" => LiteralsSectionParseError::IllegalLiteralSectionType { got: 9 },
        "LiteralsSectionParseError::GetBitsError" => LiteralsSectionParseError::GetBitsError(bits()),
        "LiteralsSectionParseError::NotEnoughBytes" => LiteralsSectionParseError::NotEnoughBytes { have: 1, need: 3 },
        "SequencesHeaderParseError::NotEnoughBytes" => SequencesHeaderParseError::NotEnoughBytes { need_at_least: 4, got: 2 },
        "SequencesHeaderParseError::ReservedBitsSet" => SequencesHeaderParseError::ReservedBitsSet { got: 0b11 },
        "FSETableError::AccLogIsZero" => FSETableError::AccLogIsZero,
        "FSETableError::AccLogTooBig" => FSETableError::AccLogTooBig { got: 10, max: 9 },
        "FSETableError::GetBitsError" => FSETableError::GetBitsError(bits()),
        "FSETableError::ProbabilityCounterMismatch" => FSETableError::ProbabilityCounterMismatch { got: 300, expected_sum: 256, symbol_probabilities: alloc::vec![1, 2, 3] },
        "FSETableError::TooManySymbols" => FSETableError::TooManySymbols { got: 300 },
        "FSEDecoderError::GetBitsError" => FSEDecoderError::GetBitsError(bits()),
        "FSEDecoderError::TableIsUninitialized" => FSEDecoderError::TableIsUninitialized,
        "HuffmanTableError::GetBitsError" => HuffmanTableError::GetBitsError(bits()),
        "HuffmanTableError::FSEDecoderError" => HuffmanTableError::FSEDecoderError(FSEDecoderError::TableIsUninitialized),
        "HuffmanTableError::FSETableError" => HuffmanTableError::FSETableError(FSETableError::AccLogIsZero),
        "HuffmanTableError::SourceIsEmpty" => HuffmanTableError::SourceIsEmpty,
        "HuffmanTableError::NotEnoughBytesForWeights" => HuffmanTableError::NotEnoughBytesForWeights { got_bytes: 1, expected_bytes: 4 },
        "HuffmanTableError::ExtraPadding" => HuffmanTableError::ExtraPadding { skipped_bits: 8 },
        "HuffmanTableError::TooManyWeights" => HuffmanTableError::TooManyWeights { got: 300 },
        "HuffmanTableError::MissingWeights" => HuffmanTableError::MissingWeights,
        "HuffmanTableError::LeftoverIsNotAPowerOf2" => HuffmanTableError::LeftoverIsNotAPowerOf2 { got: 6 },
        "HuffmanTableError::NotEnoughBytesToDecompressWeights" => HuffmanTableError::NotEnoughBytesToDecompressWeights { have: 2, need: 8 },
        "HuffmanTableError::FSETableUsedTooManyBytes" => HuffmanTableError::FSETableUsedTooManyBytes { used: 9, available_bytes: 4 },
        "HuffmanTableError::NotEnoughBytesInSource" => HuffmanTableError::NotEnoughBytesInSource { got: 2, need: 6 },
        "HuffmanTableError::WeightBiggerThanMaxNumBits" => HuffmanTableError::WeightBiggerThanMaxNumBits { got: 20 },
        "HuffmanTableError::MaxBitsTooHigh" => HuffmanTableError::MaxBitsTooHigh { got: 20 },
        "HuffmanDecoderError::GetBitsError" => HuffmanDecoderError::GetBitsError(bits()),
    );
    shown!(v;
        "GetBitsError::TooManyBits" => GetBitsError::TooManyBits {
            num_requested_bits: 65,
            limit: 64,
        },
        "BlockType::Raw" => BlockType::Raw,
        "BlockType::RLE" => BlockType::RLE,
        "BlockType::Compressed" => BlockType::Compressed,
        "BlockType::Reserved" => BlockType::Reserved,
        "LiteralsSectionType::Compressed" => LiteralsSectionType::Compressed,
        "LiteralsSectionType::Raw" => LiteralsSectionType::Raw,
        "LiteralsSectionType::RLE" => LiteralsSectionType::RLE,
        "LiteralsSectionType::Treeless" => LiteralsSectionType::Treeless,
    );
    v
}

/// Every message, frozen. Regenerate only when a message is meant to change.
const EXPECTED: &[(&str, &str, Option<&str>)] = &[
    ("FrameDescriptorError::InvalidFrameContentSizeFlag", "Invalid Frame_Content_Size_Flag; Is: 4, Should be one of: 0, 1, 2, 3", None),
    ("FrameHeaderError::WindowTooBig", "window_size bigger than allowed maximum. Is: 4398046511104, Should be lower than: 4123168604160", None),
    ("FrameHeaderError::WindowTooSmall", "window_size smaller than allowed minimum. Is: 512, Should be greater than: 1024", None),
    ("FrameHeaderError::FrameDescriptorError", "InvalidFrameContentSizeFlag { got: 4 }", Some("Invalid Frame_Content_Size_Flag; Is: 4, Should be one of: 0, 1, 2, 3")),
    ("FrameHeaderError::DictIdTooSmall", "Not enough bytes in dict_id. Is: 2, Should be: 4", None),
    ("FrameHeaderError::MismatchedFrameSize", "frame_content_size does not have the right length. Is: 8, Should be: 4", None),
    ("FrameHeaderError::FrameSizeIsZero", "frame_content_size was zero", None),
    ("FrameHeaderError::InvalidFrameSize", "Invalid frame_content_size. Is: 3, Should be one of 1, 2, 4, 8 bytes", None),
    ("ReadFrameHeaderError::MagicNumberReadError", "Error while reading magic number: unexpected end of file", Some("unexpected end of file")),
    ("ReadFrameHeaderError::BadMagicNumber", "Read wrong magic number: 0xDEADBEEF", None),
    ("ReadFrameHeaderError::FrameDescriptorReadError", "Error while reading frame descriptor: unexpected end of file", Some("unexpected end of file")),
    ("ReadFrameHeaderError::InvalidFrameDescriptor", "InvalidFrameContentSizeFlag { got: 4 }", Some("Invalid Frame_Content_Size_Flag; Is: 4, Should be one of: 0, 1, 2, 3")),
    ("ReadFrameHeaderError::WindowDescriptorReadError", "Error while reading window descriptor: unexpected end of file", Some("unexpected end of file")),
    ("ReadFrameHeaderError::DictionaryIdReadError", "Error while reading dictionary id: unexpected end of file", Some("unexpected end of file")),
    ("ReadFrameHeaderError::FrameContentSizeReadError", "Error while reading frame content size: unexpected end of file", Some("unexpected end of file")),
    ("ReadFrameHeaderError::SkipFrame", "SkippableFrame encountered with MagicNumber 0x184D2A50 and length 12 bytes", None),
    ("BlockHeaderReadError::ReadError", "Error while reading the block header", Some("unexpected end of file")),
    ("BlockHeaderReadError::FoundReservedBlock", "Reserved block occured. This is considered corruption by the documentation", None),
    ("BlockHeaderReadError::BlockTypeError", "Error getting block type: Invalid Blocktype number. Is: 3 Should be one of: 0, 1, 2, 3 (3 is reserved though", Some("Invalid Blocktype number. Is: 3 Should be one of: 0, 1, 2, 3 (3 is reserved though")),
    ("BlockHeaderReadError::BlockSizeError", "Error getting block content size: Blocksize was bigger than the absolute maximum 131072 (128kb). Is: 200000", Some("Blocksize was bigger than the absolute maximum 131072 (128kb). Is: 200000")),
    ("BlockTypeError::InvalidBlocktypeNumber", "Invalid Blocktype number. Is: 5 Should be one of: 0, 1, 2, 3 (3 is reserved though", None),
    ("BlockSizeError::BlockSizeTooLarge", "Blocksize was bigger than the absolute maximum 131072 (128kb). Is: 200000", None),
    ("DecompressBlockError::BlockContentReadError", "Error while reading the block content: unexpected end of file", Some("unexpected end of file")),
    ("DecompressBlockError::MalformedSectionHeader", "Malformed section header. Says literals would be this long: 4096 but there are only 100 bytes left", None),
    ("DecompressBlockError::DecompressedSizeTooLarge", "Malformed block wanted to generate 200000 bytes of decompressed content, maximun is: 131072", None),
    ("DecompressBlockError::DecompressLiteralsError", "MissingCompressedSize", Some("compressed size was none even though it must be set to something for compressed literals")),
    ("DecompressBlockError::LiteralsSectionParseError", "IllegalLiteralSectionType { got: 7 }", Some("Illegal literalssectiontype. Is: 7, must be in: 0, 1, 2, 3")),
    ("DecompressBlockError::SequencesHeaderParseError", "NotEnoughBytes { need_at_least: 1, got: 0 }", Some("source must have at least 1 bytes to parse header; got 0 bytes")),
    ("DecompressBlockError::DecodeSequenceError", "ZeroOffset", Some("Read an offset == 0. That is an illegal value for offsets")),
    ("DecompressBlockError::ExecuteSequencesError", "ZeroOffset", Some("Illegal offset: 0 found")),
    ("DecodeBlockContentError::DecoderStateIsFailed", "Can't decode next block if failed along the way. Results will be nonsense", None),
    ("DecodeBlockContentError::ExpectedHeaderOfPreviousBlock", "Can't decode next block body, while expecting to decode the header of the previous block. Results will be nonsense", None),
    ("DecodeBlockContentError::ReadError", "Error while reading bytes for Raw: unexpected end of file", Some("unexpected end of file")),
    ("DecodeBlockContentError::DecompressBlockError", "DecompressedSizeTooLarge { max: 131072, at_least: 200000 }", Some("Malformed block wanted to generate 200000 bytes of decompressed content, maximun is: 131072")),
    ("DecodeBufferError::NotEnoughBytesInDictionary", "Need 20 bytes from the dictionary but it is only 10 bytes long", None),
    ("DecodeBufferError::OffsetTooBig", "offset: 100 bigger than buffer: 50", None),
    ("DictionaryDecodeError::NotEnoughBytes", "The raw bytes did not contain a full valid zstd dictionary", None),
    ("DictionaryDecodeError::BadMagicNum", "Bad magic_num at start of the dictionary; Got: [\n    0x37,\n    0xA4,\n    0x30,\n    0xEC,\n], Expected: [\n    0x37,\n    0xa4,\n    0x30,\n    0xec,\n]", None),
    ("DictionaryDecodeError::FSETableError", "AccLogIsZero", Some("Acclog must be at least 1")),
    ("DictionaryDecodeError::HuffmanTableError", "SourceIsEmpty", Some("Source needs to have at least one byte")),
    ("FrameDecoderError::ReadFrameHeaderError", "BadMagicNumber(287454020)", Some("Read wrong magic number: 0x11223344")),
    ("FrameDecoderError::FrameHeaderError", "FrameSizeIsZero", Some("frame_content_size was zero")),
    ("FrameDecoderError::WindowSizeTooBig", "Specified window_size is too big; Requested: 1125899906842624, Max: 2199023255552", None),
    ("FrameDecoderError::DictionaryDecodeError", "NotEnoughBytes", Some("The raw bytes did not contain a full valid zstd dictionary")),
    ("FrameDecoderError::FailedToReadBlockHeader", "Failed to parse/decode block body: Reserved block occured. This is considered corruption by the documentation", Some("Reserved block occured. This is considered corruption by the documentation")),
    ("FrameDecoderError::FailedToReadBlockBody", "Failed to parse block header: Can't decode next block if failed along the way. Results will be nonsense", Some("Can't decode next block if failed along the way. Results will be nonsense")),
    ("FrameDecoderError::FailedToReadChecksum", "Failed to read checksum: unexpected end of file", Some("unexpected end of file")),
    ("FrameDecoderError::NotYetInitialized", "Decoder must initialized or reset before using it", None),
    ("FrameDecoderError::FailedToInitialize", "Decoder encountered error while initializing: window_size smaller than allowed minimum. Is: 0, Should be greater than: 1024", Some("window_size smaller than allowed minimum. Is: 0, Should be greater than: 1024")),
    ("FrameDecoderError::FailedToDrainDecodebuffer", "Decoder encountered error while draining the decodebuffer: unexpected end of file", Some("unexpected end of file")),
    ("FrameDecoderError::FailedToSkipFrame", "Failed to skip bytes for the length given in the frame header", None),
    ("FrameDecoderError::TruncatedFrame", "Unexpected end of input in the middle of a zstd frame", None),
    ("FrameDecoderError::TargetTooSmall", "Target must have at least as many bytes as the contentsize of the frame reports", None),
    ("FrameDecoderError::DictNotProvided", "Frame header specified dictionary id 0x1234 that wasnt provided by add_dict() or reset_with_dict()", None),
    ("FrameDecoderError::AmbiguousDict", "Frame header carries no dictionary id and 2 dictionaries are attached; which one to use is ambiguous", None),
    ("DecompressLiteralsError::MissingCompressedSize", "compressed size was none even though it must be set to something for compressed literals", None),
    ("DecompressLiteralsError::MissingNumStreams", "num_streams was none even though it must be set to something (1 or 4) for compressed literals", None),
    ("DecompressLiteralsError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("DecompressLiteralsError::HuffmanTableError", "SourceIsEmpty", Some("Source needs to have at least one byte")),
    ("DecompressLiteralsError::HuffmanDecoderError", "GetBitsError(NotEnoughRemainingBits { requested: 8, remaining: 3 })", Some("NotEnoughRemainingBits { requested: 8, remaining: 3 }")),
    ("DecompressLiteralsError::UninitializedHuffmanTable", "Tried to reuse huffman table but it was never initialized", None),
    ("DecompressLiteralsError::MissingBytesForJumpHeader", "Need 6 bytes to decode jump header, got 2 bytes", None),
    ("DecompressLiteralsError::MissingBytesForLiterals", "Need at least 10 bytes to decode literals. Have: 3 bytes", None),
    ("DecompressLiteralsError::ExtraPadding", "Padding at the end of the sequence_section was more than a byte long: 9 bits. Probably caused by data corruption", None),
    ("DecompressLiteralsError::BitstreamReadMismatch", "Bitstream was read till: 10, should have been: 12", None),
    ("DecompressLiteralsError::DecodedLiteralCountMismatch", "Did not decode enough literals: 5, Should have been: 7", None),
    ("ExecuteSequencesError::DecodebufferError", "OffsetTooBig { offset: 3, buf_len: 1 }", Some("offset: 3 bigger than buffer: 1")),
    ("ExecuteSequencesError::NotEnoughBytesForSequence", "Sequence wants to copy up to byte 100. Bytes in literalsbuffer: 50", None),
    ("ExecuteSequencesError::TooManyBytesGenerated", "Executing sequences produced more decoded bytes than allowed for one block: 200000, maximum is: 131072", None),
    ("ExecuteSequencesError::ZeroOffset", "Illegal offset: 0 found", None),
    ("DecodeSequenceError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("DecodeSequenceError::FSEDecoderError", "TableIsUninitialized", Some("Tried to use an uninitialized table!")),
    ("DecodeSequenceError::FSETableError", "TooManySymbols { got: 300 }", Some("There are too many symbols in this distribution: 300. Max: 256")),
    ("DecodeSequenceError::ExtraPadding", "Padding at the end of the sequence_section was more than a byte long: 8 bits. Probably caused by data corruption", None),
    ("DecodeSequenceError::UnsupportedOffset", "Do not support offsets bigger than 1<<32; got: 40", None),
    ("DecodeSequenceError::ZeroOffset", "Read an offset == 0. That is an illegal value for offsets", None),
    ("DecodeSequenceError::NotEnoughBytesForNumSequences", "Bytestream did not contain enough bytes to decode num_sequences", None),
    ("DecodeSequenceError::ExtraBits", "5", None),
    ("DecodeSequenceError::MissingCompressionMode", "compression modes are none but they must be set to something", None),
    ("DecodeSequenceError::MissingByteForRleLlTable", "Need a byte to read for RLE ll table", None),
    ("DecodeSequenceError::MissingByteForRleOfTable", "Need a byte to read for RLE of table", None),
    ("DecodeSequenceError::MissingByteForRleMlTable", "Need a byte to read for RLE ml table", None),
    ("LiteralsSectionParseError::IllegalLiteralSectionType", "Illegal literalssectiontype. Is: 9, must be in: 0, 1, 2, 3", None),
    ("LiteralsSectionParseError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("LiteralsSectionParseError::NotEnoughBytes", "Not enough byte to parse the literals section header. Have: 1, Need: 3", None),
    ("SequencesHeaderParseError::NotEnoughBytes", "source must have at least 4 bytes to parse header; got 2 bytes", None),
    ("SequencesHeaderParseError::ReservedBitsSet", "the reserved bits of Symbol_Compression_Modes must be zero; got 0x03", None),
    ("FSETableError::AccLogIsZero", "Acclog must be at least 1", None),
    ("FSETableError::AccLogTooBig", "Found FSE acc_log: 10 bigger than allowed maximum in this case: 9", None),
    ("FSETableError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("FSETableError::ProbabilityCounterMismatch", "The counter (300) exceeded the expected sum: 256. This means an error or corrupted data \n [1, 2, 3]", None),
    ("FSETableError::TooManySymbols", "There are too many symbols in this distribution: 300. Max: 256", None),
    ("FSEDecoderError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("FSEDecoderError::TableIsUninitialized", "Tried to use an uninitialized table!", None),
    ("HuffmanTableError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    ("HuffmanTableError::FSEDecoderError", "TableIsUninitialized", Some("Tried to use an uninitialized table!")),
    ("HuffmanTableError::FSETableError", "AccLogIsZero", Some("Acclog must be at least 1")),
    ("HuffmanTableError::SourceIsEmpty", "Source needs to have at least one byte", None),
    ("HuffmanTableError::NotEnoughBytesForWeights", "Header says there should be 4 bytes for the weights but there are only 1 bytes in the stream", None),
    ("HuffmanTableError::ExtraPadding", "Padding at the end of the sequence_section was more than a byte long: 8 bits. Probably caused by data corruption", None),
    ("HuffmanTableError::TooManyWeights", "More than 255 weights decoded (got 300 weights). Stream is probably corrupted", None),
    ("HuffmanTableError::MissingWeights", "Can't build huffman table without any weights", None),
    ("HuffmanTableError::LeftoverIsNotAPowerOf2", "Leftover must be power of two but is: 6", None),
    ("HuffmanTableError::NotEnoughBytesToDecompressWeights", "Not enough bytes in stream to decompress weights. Is: 2, Should be: 8", None),
    ("HuffmanTableError::FSETableUsedTooManyBytes", "FSE table used more bytes: 9 than were meant to be used for the whole stream of huffman weights (4)", None),
    ("HuffmanTableError::NotEnoughBytesInSource", "Source needs to have at least 6 bytes, got: 2", None),
    // The number is the table-log limit itself: `HUF_TABLELOG_MAX`, which is 12. It read 11 while
    // the decoder refused a legal depth-12 table; see `MAX_MAX_NUM_BITS`.
    ("HuffmanTableError::WeightBiggerThanMaxNumBits", "Cant have weight: 20 bigger than max_num_bits: 12", None),
    ("HuffmanTableError::MaxBitsTooHigh", "max_bits derived from weights is: 20 should be lower than: 12", None),
    ("HuffmanDecoderError::GetBitsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }", Some("Can't read 8 bits, only have 3 bits left")),
    (
        "GetBitsError::TooManyBits",
        "Cant serve this request. The reader is limited to 64 bits, requested 65 bits",
        None,
    ),
    ("BlockType::Raw", "Raw", None),
    ("BlockType::RLE", "RLE", None),
    ("BlockType::Compressed", "Compressed", None),
    ("BlockType::Reserved", "Reserverd", None),
    ("LiteralsSectionType::Compressed", "Compressed", None),
    ("LiteralsSectionType::Raw", "Raw", None),
    ("LiteralsSectionType::RLE", "RLE", None),
    ("LiteralsSectionType::Treeless", "Treeless", None),
];

/// The count, the order, the text and the source chain, in one pass.
///
/// The count is asserted first so that a new variant cannot slip in with no message check:
/// forgetting to extend the table fails on the length, not on a mismatch somewhere in the
/// middle.
#[test]
fn every_message_is_frozen() {
    let actual = observed();
    assert_eq!(
        actual.len(),
        EXPECTED.len(),
        "number of variants changed: new variant without message check"
    );
    for (i, ((got_label, got_text, got_source), (want_label, want_text, want_source))) in
        actual.iter().zip(EXPECTED).enumerate()
    {
        assert_eq!(got_label, want_label, "variant order, position {i}");
        assert_eq!(got_text, want_text, "Display of {want_label}");
        assert_eq!(
            got_source.as_deref(),
            *want_source,
            "source() of {want_label}"
        );
    }
}

/// The `From` impls, covered because `?` uses them everywhere.
///
/// The assertion that matters is the variant: a `From` mapped to the wrong variant turns every
/// `?` on that path into a misleading error, and nothing else in the crate would notice. The
/// text is frozen next to it so the wrapper's own wording is pinned too.
fn converted() -> Vec<(&'static str, String)> {
    let mut v: Vec<(&'static str, String)> = Vec::new();
    macro_rules! conv {
        ($label:expr, $ty:ty, $pat:pat, $inner:expr) => {{
            let out: $ty = ($inner).into();
            assert!(
                matches!(out, $pat),
                concat!("Conversion produced the wrong variant for ", $label)
            );
            v.push(($label, format!("{}", out)));
        }};
    }
    conv!(
        "FrameDescriptorError -> FrameHeaderError",
        FrameHeaderError,
        FrameHeaderError::FrameDescriptorError(_),
        FrameDescriptorError::InvalidFrameContentSizeFlag { got: 4 }
    );
    conv!(
        "FrameDescriptorError -> ReadFrameHeaderError",
        ReadFrameHeaderError,
        ReadFrameHeaderError::InvalidFrameDescriptor(_),
        FrameDescriptorError::InvalidFrameContentSizeFlag { got: 4 }
    );
    conv!(
        "io::Error -> BlockHeaderReadError",
        BlockHeaderReadError,
        BlockHeaderReadError::ReadError(_),
        io()
    );
    conv!(
        "BlockTypeError -> BlockHeaderReadError",
        BlockHeaderReadError,
        BlockHeaderReadError::BlockTypeError(_),
        BlockTypeError::InvalidBlocktypeNumber { num: 3 }
    );
    conv!(
        "BlockSizeError -> BlockHeaderReadError",
        BlockHeaderReadError,
        BlockHeaderReadError::BlockSizeError(_),
        BlockSizeError::BlockSizeTooLarge { size: 200_000 }
    );
    conv!(
        "io::Error -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::BlockContentReadError(_),
        io()
    );
    conv!(
        "DecompressLiteralsError -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::DecompressLiteralsError(_),
        DecompressLiteralsError::MissingCompressedSize
    );
    conv!(
        "LiteralsSectionParseError -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::LiteralsSectionParseError(_),
        LiteralsSectionParseError::IllegalLiteralSectionType { got: 7 }
    );
    conv!(
        "SequencesHeaderParseError -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::SequencesHeaderParseError(_),
        SequencesHeaderParseError::NotEnoughBytes {
            need_at_least: 1,
            got: 0
        }
    );
    conv!(
        "DecodeSequenceError -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::DecodeSequenceError(_),
        DecodeSequenceError::ZeroOffset
    );
    conv!(
        "ExecuteSequencesError -> DecompressBlockError",
        DecompressBlockError,
        DecompressBlockError::ExecuteSequencesError(_),
        ExecuteSequencesError::ZeroOffset
    );
    conv!(
        "DecompressBlockError -> DecodeBlockContentError",
        DecodeBlockContentError,
        DecodeBlockContentError::DecompressBlockError(_),
        DecompressBlockError::DecompressedSizeTooLarge {
            max: 131072,
            at_least: 200_000
        }
    );
    conv!(
        "FSETableError -> DictionaryDecodeError",
        DictionaryDecodeError,
        DictionaryDecodeError::FSETableError(_),
        FSETableError::AccLogIsZero
    );
    conv!(
        "HuffmanTableError -> DictionaryDecodeError",
        DictionaryDecodeError,
        DictionaryDecodeError::HuffmanTableError(_),
        HuffmanTableError::SourceIsEmpty
    );
    conv!(
        "DictionaryDecodeError -> FrameDecoderError",
        FrameDecoderError,
        FrameDecoderError::DictionaryDecodeError(_),
        DictionaryDecodeError::NotEnoughBytes
    );
    conv!(
        "BlockHeaderReadError -> FrameDecoderError",
        FrameDecoderError,
        FrameDecoderError::FailedToReadBlockHeader(_),
        BlockHeaderReadError::FoundReservedBlock
    );
    conv!(
        "FrameHeaderError -> FrameDecoderError",
        FrameDecoderError,
        FrameDecoderError::FrameHeaderError(_),
        FrameHeaderError::FrameSizeIsZero
    );
    conv!(
        "ReadFrameHeaderError -> FrameDecoderError",
        FrameDecoderError,
        FrameDecoderError::ReadFrameHeaderError(_),
        ReadFrameHeaderError::BadMagicNumber(0x1122_3344)
    );
    conv!(
        "HuffmanDecoderError -> DecompressLiteralsError",
        DecompressLiteralsError,
        DecompressLiteralsError::HuffmanDecoderError(_),
        HuffmanDecoderError::GetBitsError(bits())
    );
    conv!(
        "GetBitsError -> DecompressLiteralsError",
        DecompressLiteralsError,
        DecompressLiteralsError::GetBitsError(_),
        bits()
    );
    conv!(
        "HuffmanTableError -> DecompressLiteralsError",
        DecompressLiteralsError,
        DecompressLiteralsError::HuffmanTableError(_),
        HuffmanTableError::SourceIsEmpty
    );
    conv!(
        "DecodeBufferError -> ExecuteSequencesError",
        ExecuteSequencesError,
        ExecuteSequencesError::DecodebufferError(_),
        DecodeBufferError::OffsetTooBig {
            offset: 3,
            buf_len: 1
        }
    );
    conv!(
        "GetBitsError -> DecodeSequenceError",
        DecodeSequenceError,
        DecodeSequenceError::GetBitsError(_),
        bits()
    );
    conv!(
        "FSETableError -> DecodeSequenceError",
        DecodeSequenceError,
        DecodeSequenceError::FSETableError(_),
        FSETableError::TooManySymbols { got: 300 }
    );
    conv!(
        "FSEDecoderError -> DecodeSequenceError",
        DecodeSequenceError,
        DecodeSequenceError::FSEDecoderError(_),
        FSEDecoderError::TableIsUninitialized
    );
    conv!(
        "GetBitsError -> LiteralsSectionParseError",
        LiteralsSectionParseError,
        LiteralsSectionParseError::GetBitsError(_),
        bits()
    );
    conv!(
        "GetBitsError -> FSETableError",
        FSETableError,
        FSETableError::GetBitsError(_),
        bits()
    );
    conv!(
        "GetBitsError -> FSEDecoderError",
        FSEDecoderError,
        FSEDecoderError::GetBitsError(_),
        bits()
    );
    conv!(
        "GetBitsError -> HuffmanTableError",
        HuffmanTableError,
        HuffmanTableError::GetBitsError(_),
        bits()
    );
    conv!(
        "FSEDecoderError -> HuffmanTableError",
        HuffmanTableError,
        HuffmanTableError::FSEDecoderError(_),
        FSEDecoderError::TableIsUninitialized
    );
    conv!(
        "FSETableError -> HuffmanTableError",
        HuffmanTableError,
        HuffmanTableError::FSETableError(_),
        FSETableError::AccLogIsZero
    );
    conv!(
        "GetBitsError -> HuffmanDecoderError",
        HuffmanDecoderError,
        HuffmanDecoderError::GetBitsError(_),
        bits()
    );
    v
}

/// Frozen once: these strings are what a caller sees when `?` converts.
const EXPECTED_CONVERSIONS: &[(&str, &str)] = &[
    ("FrameDescriptorError -> FrameHeaderError", "InvalidFrameContentSizeFlag { got: 4 }"),
    ("FrameDescriptorError -> ReadFrameHeaderError", "InvalidFrameContentSizeFlag { got: 4 }"),
    ("io::Error -> BlockHeaderReadError", "Error while reading the block header"),
    ("BlockTypeError -> BlockHeaderReadError", "Error getting block type: Invalid Blocktype number. Is: 3 Should be one of: 0, 1, 2, 3 (3 is reserved though"),
    ("BlockSizeError -> BlockHeaderReadError", "Error getting block content size: Blocksize was bigger than the absolute maximum 131072 (128kb). Is: 200000"),
    ("io::Error -> DecompressBlockError", "Error while reading the block content: unexpected end of file"),
    ("DecompressLiteralsError -> DecompressBlockError", "MissingCompressedSize"),
    ("LiteralsSectionParseError -> DecompressBlockError", "IllegalLiteralSectionType { got: 7 }"),
    ("SequencesHeaderParseError -> DecompressBlockError", "NotEnoughBytes { need_at_least: 1, got: 0 }"),
    ("DecodeSequenceError -> DecompressBlockError", "ZeroOffset"),
    ("ExecuteSequencesError -> DecompressBlockError", "ZeroOffset"),
    ("DecompressBlockError -> DecodeBlockContentError", "DecompressedSizeTooLarge { max: 131072, at_least: 200000 }"),
    ("FSETableError -> DictionaryDecodeError", "AccLogIsZero"),
    ("HuffmanTableError -> DictionaryDecodeError", "SourceIsEmpty"),
    ("DictionaryDecodeError -> FrameDecoderError", "NotEnoughBytes"),
    ("BlockHeaderReadError -> FrameDecoderError", "Failed to parse/decode block body: Reserved block occured. This is considered corruption by the documentation"),
    ("FrameHeaderError -> FrameDecoderError", "FrameSizeIsZero"),
    ("ReadFrameHeaderError -> FrameDecoderError", "BadMagicNumber(287454020)"),
    ("HuffmanDecoderError -> DecompressLiteralsError", "GetBitsError(NotEnoughRemainingBits { requested: 8, remaining: 3 })"),
    ("GetBitsError -> DecompressLiteralsError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("HuffmanTableError -> DecompressLiteralsError", "SourceIsEmpty"),
    ("DecodeBufferError -> ExecuteSequencesError", "OffsetTooBig { offset: 3, buf_len: 1 }"),
    ("GetBitsError -> DecodeSequenceError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("FSETableError -> DecodeSequenceError", "TooManySymbols { got: 300 }"),
    ("FSEDecoderError -> DecodeSequenceError", "TableIsUninitialized"),
    ("GetBitsError -> LiteralsSectionParseError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("GetBitsError -> FSETableError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("GetBitsError -> FSEDecoderError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("GetBitsError -> HuffmanTableError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
    ("FSEDecoderError -> HuffmanTableError", "TableIsUninitialized"),
    ("FSETableError -> HuffmanTableError", "AccLogIsZero"),
    ("GetBitsError -> HuffmanDecoderError", "NotEnoughRemainingBits { requested: 8, remaining: 3 }"),
];

#[test]
fn every_conversion_is_frozen() {
    let actual = converted();
    assert_eq!(
        actual.len(),
        EXPECTED_CONVERSIONS.len(),
        "number of From impls changed"
    );
    for ((got_label, got_text), (want_label, want_text)) in actual.iter().zip(EXPECTED_CONVERSIONS)
    {
        assert_eq!(got_label, want_label);
        assert_eq!(got_text, want_text, "text after conversion of {want_label}");
    }
}

/// Exact text for every `FrameFormatError` variant: the `Display` impl has no mutable operators
/// inside the match, so its mutation site replaces the whole body with `Ok(Default::default())`.
#[test]
fn frame_format_error_display_is_exact_for_every_variant() {
    let table: [(FrameFormatError, &str); 4] = [
        (
            FrameFormatError::TooShort { got: 3 },
            "Not enough bytes for a zstd magic number: got 3, need 4",
        ),
        (
            FrameFormatError::NotZstd {
                magic_number: 0x1234_ABCD,
            },
            "Not a zstd frame: magic number 0x1234ABCD is neither zstd nor a known legacy version",
        ),
        (
            FrameFormatError::SkippableFrame {
                magic_number: 0x184D_2A50,
            },
            "Skippable frame with magic number 0x184D2A50; it has no zstd format version",
        ),
        (
            FrameFormatError::UnsupportedLegacyVersion { version: 1 },
            "Unsupported legacy zstd format version 1 (v0.1); this build does not decode it",
        ),
    ];
    for (error, expected) in table {
        assert_eq!(error.to_string(), expected, "{error:?}");
    }
}

/// `is_truncated` is true for `TruncatedFrame` and false for every other variant, so the two
/// boolean-replacement mutants both fail on the table.
#[test]
fn legacy_is_truncated_is_true_only_for_truncated_frame() {
    let table: [(&str, LegacyDecodeError, bool); 11] = [
        (
            "TruncatedFrame",
            LegacyDecodeError::TruncatedFrame {
                section: LegacyFrameSection::BlockBody,
                block_index: 2,
                offset: 7,
                needed: 4,
                available: 1,
            },
            true,
        ),
        (
            "Read",
            LegacyDecodeError::Read {
                section: LegacyFrameSection::Magic,
                block_index: 0,
                source: io(),
            },
            false,
        ),
        (
            "Corrupt",
            LegacyDecodeError::Corrupt {
                block_index: 1,
                offset: 9,
                reason: "bad field",
            },
            false,
        ),
        (
            "ReservedWindowDescriptorBits",
            LegacyDecodeError::ReservedWindowDescriptorBits { descriptor: 0x10 },
            false,
        ),
        (
            "ReservedFrameDescriptorBits",
            LegacyDecodeError::ReservedFrameDescriptorBits {
                descriptor: 0x20,
                mask: 0x20,
            },
            false,
        ),
        (
            "HuffmanTableNotInContext",
            LegacyDecodeError::HuffmanTableNotInContext { block_index: 0 },
            false,
        ),
        (
            "WindowLogTooLarge",
            LegacyDecodeError::WindowLogTooLarge { window_log: 32 },
            false,
        ),
        (
            "WindowSizeTooLarge",
            LegacyDecodeError::WindowSizeTooLarge {
                window_size: 1 << 42,
            },
            false,
        ),
        (
            "ContentSizeMismatch",
            LegacyDecodeError::ContentSizeMismatch {
                declared: 10,
                actual: 9,
            },
            false,
        ),
        (
            "FseTable",
            LegacyDecodeError::FseTable(FSETableError::AccLogIsZero),
            false,
        ),
        (
            "HuffmanTable",
            LegacyDecodeError::HuffmanTable(HuffmanTableError::SourceIsEmpty),
            false,
        ),
    ];
    for (label, error, expected) in table {
        assert_eq!(error.is_truncated(), expected, "{label}");
    }
}

/// The wrapping `LegacyDecodeError` reports the inner error through `source()`, not `None`.
#[test]
fn frame_decoder_error_legacy_source_is_the_inner_error() {
    let outer = FrameDecoderError::LegacyDecodeError(LegacyDecodeError::Corrupt {
        block_index: 2,
        offset: 15,
        reason: "bad field",
    });
    let source = StdError::source(&outer)
        .expect("FrameDecoderError::LegacyDecodeError must expose its inner error");
    assert_eq!(
        source.to_string(),
        "corrupt legacy frame in block 2 at byte 15: bad field"
    );
}
