#[cfg(test)]
mod tests {
    use super::*;

    /// `hash2` must agree with the reference's arithmetic, including the 32-bit wrap and the
    /// byte-frequencies case. Values from the reference's own `hash2`, compiled with the same
    /// constants.
    #[test]
    fn the_two_byte_hash_matches_the_reference() {
        let src: [u8; 4] = [0x11, 0x22, 0xff, 0x00];
        assert_eq!(hash2(&src, 0, 8), 0x11, "hashLog 8 is the raw byte");
        assert_eq!(hash2(&src, 2, 8), 0xff);
        assert_eq!(
            hash2(&src, 0, 9),
            (0x2211u32.wrapping_mul(KNUTH) >> 23) as usize
        );
        assert_eq!(
            hash2(&src, 0, 10),
            (0x2211u32.wrapping_mul(KNUTH) >> 22) as usize
        );
    }

    /// Fill helpers shared with `~/.cache/rrl-zstd-ref/ct/splitgolden.c`, which is where the
    /// expected values below were measured: the reference's own `ZSTD_splitBlock` on these exact
    /// bytes. Pinning the reference rather than this port's arithmetic is the point - a threshold
    /// typed wrong would agree with itself.
    fn fill_switch(block: &mut [u8]) {
        const FIRST: &[u8] = b"log line alpha";
        const SECOND: &[u8] = b"COMPLETELY DIFFERENT";
        let half = block.len() / 2;
        for (index, byte) in block.iter_mut().enumerate() {
            *byte = if index < half {
                FIRST[index % FIRST.len()]
            } else {
                SECOND[index % SECOND.len()]
            };
        }
    }

    fn fill_uniform(block: &mut [u8]) {
        const PATTERN: &[u8] = b"etaoin shrdlu";
        for (index, byte) in block.iter_mut().enumerate() {
            *byte = PATTERN[index % PATTERN.len()];
        }
    }

    /// A block of one repeated pattern does not split: no chunk is far enough from the accumulated
    /// past to cross the threshold. The reference returns the whole block here too.
    #[test]
    fn a_uniform_block_is_not_split() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_uniform(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(splitter.split_block(&block, 4), 128 << 10);
    }

    /// A block whose two halves share nothing splits exactly in the middle, and on every level the
    /// automatic path can derive - the coarse levels sample less but see the same discontinuity.
    #[test]
    fn a_content_change_splits_in_the_middle_at_every_level() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_switch(&mut block);
        for level in 1..=4u8 {
            let mut splitter = PreSplitter::new();
            assert_eq!(
                splitter.split_block(&block, level),
                64 << 10,
                "split level {}",
                level
            );
        }
    }

    /// The split lands on a chunk boundary, never between them, and never before the first
    /// comparison - both are properties the block loop relies on.
    #[test]
    fn a_split_lands_on_a_chunk_boundary_inside_the_block() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_switch(&mut block);
        let mut splitter = PreSplitter::new();
        let split = splitter.split_block(&block, 4);
        assert!(
            split < block.len(),
            "changing content must produce a split"
        );
        assert_eq!(split % CHUNK_SIZE, 0);
        assert!(split >= CHUNK_SIZE);
    }
}
