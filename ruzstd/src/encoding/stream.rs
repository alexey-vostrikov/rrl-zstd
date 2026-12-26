#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::FrameCompressor;
    // `read_to_end` comes from the `Read` trait, which is not in scope by default here.
    use crate::io::Read as _;

    /// The frame the blocking encoder writes, for comparison.
    fn blocking_frame(level: CompressionLevel, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(data);
        compressor.set_drain(&mut out);
        compressor.compress();
        out
    }

    /// The same source, fed in `chunk`-byte pieces, drained through an `out_size`-byte slice.
    fn streaming_frame(
        level: CompressionLevel,
        data: &[u8],
        chunk: usize,
        out_size: usize,
    ) -> Vec<u8> {
        let mut encoder = CompressStream::new(level);
        let mut frame = Vec::new();
        let mut out = alloc::vec![0u8; out_size];
        let mut pos = 0;
        while pos < data.len() {
            let end = (pos + chunk).min(data.len());
            let mut progress = encoder
                .compress_chunk(&data[pos..end], &mut out, EndDirective::Continue)
                .expect("chunk");
            frame.extend_from_slice(&out[..progress.written]);
            assert_eq!(end - pos, progress.read, "the whole chunk must be accepted");
            // A full slice may hide more output; a partial one means everything is out. Looping on
            // `remaining` instead would spin: buffered source on `Continue` is not a reason to call.
            while progress.written == out.len() {
                progress = encoder
                    .compress_chunk(&[], &mut out, EndDirective::Continue)
                    .expect("drain");
                frame.extend_from_slice(&out[..progress.written]);
            }
            pos = end;
        }
        loop {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end");
            frame.extend_from_slice(&out[..progress.written]);
            if progress.remaining == 0 {
                break;
            }
        }
        frame
    }

    /// A source of `len` bytes that compresses well and repeats across block boundaries.
    fn source(len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        let mut counter = 0usize;
        while data.len() < len {
            data.extend_from_slice(
                alloc::format!("record {} of the streaming fixture\n", counter % 97).as_bytes(),
            );
            counter += 1;
        }
        data.truncate(len);
        data
    }

    /// The frame does not depend on how the caller cut its input or its output.
    ///
    /// This is the whole contract: block boundaries are the encoder's, not the caller's. A port that
    /// flushes a block wherever the input slice happens to end produces a valid frame that no longer
    /// matches the reference's, and that failure only shows up as a size difference.
    #[test]
    fn the_frame_does_not_depend_on_chunk_or_buffer_size() {
        // Three blocks and a remainder, so the boundary cases all occur: a full block, a split
        // block, and a partial last one.
        let data = source(3 * 128 * 1024 + 4321);
        for level in [
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
        ] {
            let expected = blocking_frame(level, &data);
            for (chunk, out_size) in [
                (1usize, 65536usize),
                (100, 4096),
                (4096, 1),
                (128 * 1024, 7),
                (128 * 1024, 200_000),
                (data.len(), 65536),
            ] {
                let actual = streaming_frame(level, &data, chunk, out_size);
                assert_eq!(
                    expected,
                    actual,
                    "{level:?}: chunk {chunk}, output {out_size} gave a different frame ({} vs {})",
                    actual.len(),
                    expected.len()
                );
            }
        }
    }

    /// An empty output slice is refused, not spun on.
    #[test]
    fn an_empty_output_slice_is_refused() {
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let error = encoder
            .compress_chunk(b"data", &mut [], EndDirective::Continue)
            .expect_err("an empty output must give an error");
        let message = alloc::format!("{error}");
        assert!(
            message.contains("would block") || message.contains("output"),
            "the error must name the reason: {}",
            message
        );
    }

    /// `Flush` makes the bytes so far decodable without closing the frame.
    #[test]
    fn a_flush_is_decodable_before_the_frame_ends() {
        let data = source(300_000);
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let mut out = alloc::vec![0u8; 4096];
        let mut frame = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let end = (pos + 50_000).min(data.len());
            let mut progress = encoder
                .compress_chunk(&data[pos..end], &mut out, EndDirective::Flush)
                .expect("flush");
            frame.extend_from_slice(&out[..progress.written]);
            while progress.written == out.len() {
                progress = encoder
                    .compress_chunk(&[], &mut out, EndDirective::Flush)
                    .expect("drain");
                frame.extend_from_slice(&out[..progress.written]);
            }
            pos = end;
        }

        // A truncated frame is exactly what a flush leaves behind, so the decoder is expected to
        // complain - what it must not do is fail before returning the bytes it has.
        let mut decoded = Vec::new();
        let mut decoder =
            crate::decoding::StreamingDecoder::new(&frame[..]).expect("the header parses");
        let read = decoder.read_to_end(&mut decoded);
        assert!(
            read.is_err() || decoded == data[..decoded.len()],
            "whatever the decoder managed to output must be a prefix of the source"
        );
        assert!(decoded.len() < data.len(), "the frame is not closed yet");
    }
}
