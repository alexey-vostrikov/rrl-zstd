//! `tests/largeDictionary.c` from the reference, scaled to something `cargo test` can run.
//!
//! The reference's file is one property: a frame compressed in pieces still decodes to its source
//! *while it is still open*. Every other gate in this repository compares finished frames, so a
//! decoder that only gets the tail right once the last block arrives would pass all of them. The
//! reference compresses 1 GiB of `RDG_genBuffer` eleven times - ten with `ZSTD_e_continue`, one
//! with `ZSTD_e_end` - and after every step feeds what has come out back to a decoder.
//!
//! The scaled run keeps the generator and the seed (`0xbeefcafe`, match probability 1.0), uses
//! 64 MiB of source in eight 8 MiB pieces, and adds the check the C file does not make: the bytes
//! the decoder has produced so far are compared with the same prefix of the source. The window is
//! the one the reference's parameter set resolves to for a 64 MiB source; leaving it at the
//! reference's 31 bits would make the scaled test allocate 2 GiB of match state for a 64 MiB
//! source.
//!
//! The full 1 GiB x 11 run is `large_dictionary_full_size`, ignored by default and run by hand;
//! it is deliberately not part of `scripts/tests.sh`.
//!
//! The second property is ours, not the reference's: the frame must not depend on how the caller
//! cut its input. One piece and eight pieces are compared byte for byte, in both the default and
//! the single-threaded layout. The third is parity with the reference CLI at the same scale, again
//! in both layouts: `cmp`, never a length.

mod common;

use common::datagen;
use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::stream::{CompressStream, EndDirective};
use ruzstd::encoding::{
    CompressionLevel, CompressionParameterOverrides, CompressionParameters, EncodingError,
};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const MIB: usize = 1024 * 1024;
/// The scaled source: eight 8 MiB pieces, exactly the shape the task asks for.
const DATA_SIZE: usize = 64 * MIB;
const CHUNK_SIZE: usize = 8 * MIB;
const SEED: u32 = 0xbeef_cafe;

/// The reference's `--zstd=` set from `largeDictionary.c`, spelled the way a user would.
const ZSTD_PARAMS: &str = "--zstd=wlog=31,hlog=10,clog=10,slog=1,mml=7,tlen=7,strategy=7";

/// The ten `ZSTD_CCtx_setParameter` calls in the reference's `main`.
fn reference_overrides() -> CompressionParameterOverrides {
    CompressionParameterOverrides {
        window_log: Some(31),
        chain_log: Some(10),
        hash_log: Some(10),
        search_log: Some(1),
        min_match: Some(7),
        target_length: Some(7),
        // `ZSTD_btopt`, the reference's number seven.
        strategy: Some(7),
    }
}

/// The reference's parameters: level 3's row, then the explicit set, then the source-size adjust.
///
/// `src_size` is the size used to resolve the row and the window, not necessarily the size the
/// frame pledges. The streaming test resolves it for the scaled source but pledges nothing, so the
/// frame honestly says its size is unknown while the match state is only as large as the source.
fn reference_parameters(src_size: Option<u64>) -> CompressionParameters {
    CompressionParameters::for_size(CompressionLevel::numeric(3), src_size)
        .with_overrides(&reference_overrides(), src_size)
}

fn source(len: usize) -> Vec<u8> {
    datagen::gen_buffer(len, 1.0, 0.0, SEED)
}

/// Feed one chunk and take every byte the encoder releases, the way the module documents.
fn feed(
    encoder: &mut CompressStream,
    input: &[u8],
    output: &mut [u8],
    end: EndDirective,
    frame: &mut Vec<u8>,
) -> Result<(), EncodingError> {
    let mut progress = encoder.compress_chunk(input, output, end)?;
    frame.extend_from_slice(&output[..progress.written]);
    if matches!(end, EndDirective::End) {
        while progress.remaining != 0 {
            progress = encoder.compress_chunk(&[], output, end)?;
            frame.extend_from_slice(&output[..progress.written]);
        }
    } else {
        // A full slice may hide output; a partial one means there is none left. `remaining` is a
        // report, not a reason to call again: buffered source on `Continue` is normal.
        while progress.written == output.len() {
            progress = encoder.compress_chunk(&[], output, end)?;
            frame.extend_from_slice(&output[..progress.written]);
        }
    }
    Ok(())
}

/// Decode every byte the frame has produced so far, including the window the decoder retains.
///
/// `FrameDecoder::read` stops `window_size` bytes short while the frame is open. That is correct
/// for a decoder that will continue - a later match may refer to those bytes - but a check of a
/// partial frame has to see them, and this decoder will not decode further. `drain_decoded` is the
/// terminal drain for exactly that case.
fn decode_prefix(frame: &[u8], capacity: usize) -> (Vec<u8>, bool) {
    let mut decoder = FrameDecoder::new();
    // The frame may advertise a 31-bit window; the default limit is 128 MiB.
    decoder.set_max_window_size(1u64 << 31);
    let mut output = vec![0u8; capacity];
    let mut written = 0usize;
    let mut position = 0usize;
    loop {
        let (read, produced) = decoder
            .decode_from_to(&frame[position..], &mut output[written..])
            .expect("частичный кадр обязан декодироваться");
        position += read;
        written += produced;
        if read == 0 {
            break;
        }
        assert!(position <= frame.len(), "декодер прочитал больше кадра");
    }
    loop {
        let drained = decoder
            .drain_decoded(&mut output[written..])
            .expect("слив декодированного");
        if drained == 0 {
            break;
        }
        written += drained;
    }
    output.truncate(written);
    let finished = decoder.is_finished();
    (output, finished)
}

#[derive(Clone, Copy)]
struct Layout {
    name: &'static str,
    mt: bool,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        name: "default",
        mt: true,
    },
    Layout {
        name: "single",
        mt: false,
    },
];

/// Compress `data` in `pieces` equal chunks plus the closing `End`, checking after every step.
///
/// Returns the frame and the number of source bytes compared across the steps.
fn stream_and_check(data: &[u8], pieces: usize, layout: Layout, label: &str) -> (Vec<u8>, usize) {
    let parameters = reference_parameters(Some(data.len() as u64));
    // The parameters are resolved for the source, but the frame does not pledge it: the source
    // genuinely arrives over time, which is the reference file's shape.
    let mut encoder = CompressStream::with_parameters(parameters, None);
    encoder.set_mt_layout(layout.mt);

    let mut output = vec![0u8; CHUNK_SIZE];
    let mut frame = Vec::new();
    let mut checked = 0usize;
    let piece = data.len() / pieces;
    assert_eq!(
        piece * pieces,
        data.len(),
        "источник обязан делиться на куски"
    );

    for step in 0..pieces {
        let input = &data[step * piece..(step + 1) * piece];
        feed(
            &mut encoder,
            input,
            &mut output,
            EndDirective::Continue,
            &mut frame,
        )
        .expect("кусок с continue");
        let (decoded, finished) = decode_prefix(&frame, data.len());
        assert!(
            !finished,
            "[{label} {}/{}] кадр закрылся после continue-куска {}",
            layout.name, pieces, step
        );
        assert!(
            decoded.len() <= (step + 1) * piece,
            "[{label} {}/{}] декодер отдал больше, чем подано: {} > {}",
            layout.name,
            pieces,
            decoded.len(),
            (step + 1) * piece
        );
        assert_eq!(
            &data[..decoded.len()],
            &decoded[..],
            "[{label} {}/{}] шаг {}: первые {} байт разошлись",
            layout.name,
            pieces,
            step,
            decoded.len()
        );
        checked += decoded.len();
        eprintln!(
            "large-dictionary: {label} {} {}/{}: кадр {} Б, распаковано и сверено {} Б",
            layout.name,
            pieces,
            step + 1,
            frame.len(),
            decoded.len()
        );
    }

    feed(
        &mut encoder,
        &[],
        &mut output,
        EndDirective::End,
        &mut frame,
    )
    .expect("финальный end");
    let (decoded, finished) = decode_prefix(&frame, data.len());
    assert!(
        finished,
        "[{label} {}] кадр обязан завершиться",
        layout.name
    );
    assert_eq!(
        data.len(),
        decoded.len(),
        "[{label} {}] распаковано не весь источник",
        layout.name
    );
    assert_eq!(
        data,
        &decoded[..],
        "[{label} {}] завершённый кадр разошёлся с источником",
        layout.name
    );
    checked += decoded.len();
    eprintln!(
        "large-dictionary: {label} {} финал: кадр {} Б, распаковано {} Б",
        layout.name,
        frame.len(),
        decoded.len()
    );
    (frame, checked)
}

/// The reference's `compress()` loop, scaled and strengthened with a comparison.
///
/// After every `e_continue` piece everything the encoder has released is decoded from the start of
/// the frame and compared with that prefix of the source; after `e_end` the frame must be finished
/// and the whole source must be back. The one-piece run exists only for the chunking comparison.
#[test]
fn large_dictionary_midstream_roundtrip_and_chunking() {
    let data = source(DATA_SIZE);
    for layout in LAYOUTS {
        let (one, one_checked) = stream_and_check(&data, 1, layout, "разбиение");
        let (eight, eight_checked) = stream_and_check(&data, 8, layout, "разбиение");
        assert_eq!(
            one,
            eight,
            "[{}] кадр зависит от разбиения: 1 кусок {} Б, 8 кусков {} Б",
            layout.name,
            one.len(),
            eight.len()
        );
        assert!(one_checked >= data.len(), "ни один байт не сверен");
        assert!(eight_checked >= data.len(), "ни один байт не сверен");
        eprintln!(
            "large-dictionary: {} — 1 кусок = 8 кусков, {} Б, сверено {} и {} Б",
            layout.name,
            one.len(),
            one_checked,
            eight_checked
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Parity with the reference CLI at the same scale
// ---------------------------------------------------------------------------------------------

fn reference_path() -> PathBuf {
    PathBuf::from(std::env::var("RRL_ZSTD_REF").unwrap_or_else(|_| {
        format!(
            "{}/.cache/rrl-zstd-ref/1.6.0/zstd",
            std::env::var("HOME").unwrap_or_default()
        )
    }))
}

fn our_path() -> PathBuf {
    match std::env::var_os("RRL_ZSTD_OUR") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_zstd")),
    }
}

fn md5(bytes: &[u8]) -> String {
    let mut child = Command::new("md5sum")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("md5sum обязан запускаться");
    child
        .stdin
        .take()
        .expect("md5sum stdin")
        .write_all(bytes)
        .expect("передать кадр в md5sum");
    let output = child.wait_with_output().expect("md5sum обязан завершиться");
    assert!(output.status.success(), "md5sum завершился с ошибкой");
    String::from_utf8(output.stdout)
        .expect("md5sum печатает ASCII")
        .split_whitespace()
        .next()
        .expect("md5sum печатает сумму")
        .to_string()
}

fn run_cli(binary: &Path, layout: Layout, input: &Path) -> Vec<u8> {
    let mut command = Command::new(binary);
    command.arg("-q");
    if !layout.mt {
        command.arg("--single-thread");
    }
    command.arg(ZSTD_PARAMS).arg("--check").arg("-c").arg(input);
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("не удалось запустить {}: {error}", binary.display()));
    assert!(
        output.status.success(),
        "{} {} вышел с {:?}: {}",
        binary.display(),
        layout.name,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stdout.is_empty(),
        "{} {} написал пустой кадр",
        binary.display(),
        layout.name
    );
    output.stdout
}

fn requested_layouts() -> Vec<Layout> {
    let raw = std::env::var("RRL_LAYOUTS").unwrap_or_else(|_| "default single".to_string());
    let mut layouts = Vec::new();
    for name in raw.split_whitespace() {
        let layout = LAYOUTS
            .iter()
            .copied()
            .find(|layout| layout.name == name)
            .unwrap_or_else(|| panic!("large-dictionary: неизвестная раскладка '{}'", name));
        layouts.push(layout);
    }
    if layouts.is_empty() {
        eprintln!("large-dictionary: 0 из 0 — ни одна раскладка не запрошена");
        panic!("large-dictionary: пустой прогон — это отказ, а не успех");
    }
    layouts
}

#[test]
fn large_dictionary_cli_parity() {
    let layouts = requested_layouts();
    let reference = reference_path();
    if !reference.is_file() {
        eprintln!(
            "large-dictionary: эталон {} недоступен, сверка пропущена",
            reference.display()
        );
        eprintln!(
            "large-dictionary: 0 из {} — эталон не сверен",
            layouts.len()
        );
        return;
    }
    let probe = Command::new(&reference)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("эталон {} не запускается: {error}", reference.display()));
    assert!(
        probe.status.success(),
        "эталон {} не запускается: {}",
        reference.display(),
        String::from_utf8_lossy(&probe.stderr)
    );

    let data = source(DATA_SIZE);
    let scratch = std::env::temp_dir().join(format!(
        "ruzstd-large-dictionary-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).expect("рабочий каталог");
    let input = scratch.join("input.bin");
    fs::write(&input, &data).expect("вход");
    assert!(
        fs::metadata(&input).expect("метаданные входа").len() as usize == DATA_SIZE,
        "вход не того размера"
    );

    let our = our_path();
    let mut compared = 0usize;
    let mut same = 0usize;
    for layout in layouts {
        let ours = run_cli(&our, layout, &input);
        let theirs = run_cli(&reference, layout, &input);
        compared += 1;
        let verdict = if ours == theirs {
            same += 1;
            "РАВЕН"
        } else {
            "РАЗН"
        };
        if ours != theirs {
            let at = ours
                .iter()
                .zip(&theirs)
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| ours.len().min(theirs.len()));
            panic!(
                "large-dictionary: {} разошёлся на байте {} (наш {} Б, эталон {} Б)",
                layout.name,
                at,
                ours.len(),
                theirs.len()
            );
        }
        eprintln!(
            "large-dictionary: {} наш {} Б md5 {}, эталон {} Б md5 {} — {}",
            layout.name,
            ours.len(),
            md5(&ours),
            theirs.len(),
            md5(&theirs),
            verdict
        );
    }
    eprintln!(
        "large-dictionary: {} из {} кадров побайтно совпали",
        same, compared
    );
    let _ = fs::remove_dir_all(&scratch);
}

// ---------------------------------------------------------------------------------------------
// The full 1 GiB x 11 run, by hand
// ---------------------------------------------------------------------------------------------

/// The reference's full size: 1 GiB generated once, then compressed eleven times.
///
/// Not in `scripts/tests.sh`: it needs a 1 GiB source, a ~1 GiB output slice and the decoder's
/// window. Run with
///
/// ```sh
/// cargo test --release --features cli -p ruzstd --test large_dictionary -- --ignored --nocapture
/// ```
///
/// The check is incremental rather than a fresh decode of the whole prefix at every step: that
/// would be 66 GiB of redundant decoding on top of the run itself. A fresh decoder is still not
/// used, because draining its window would invalidate the next match; every byte is compared once,
/// as it is released, and the retained tail is compared when the frame closes.
#[test]
#[ignore = "11 GiB and several GiB of buffers; run by hand"]
fn large_dictionary_full_size() {
    const FULL_CHUNK: usize = 1 << 30;
    const FULL_CHUNKS: usize = 11;
    let start = Instant::now();
    let data = source(FULL_CHUNK);
    eprintln!(
        "large-dictionary full: источник {} Б, {} кусков",
        data.len(),
        FULL_CHUNKS
    );

    // The reference resolves the row for an unknown source, which is what its streaming API has.
    let parameters = reference_parameters(None);
    let mut encoder = CompressStream::with_parameters(parameters, None);
    encoder.set_mt_layout(true);

    let output_size = FULL_CHUNK + FULL_CHUNK / 64 + 1024;
    let mut output = vec![0u8; output_size];
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(1u64 << 31);
    // Output is compared in 1 MiB pieces; the decoder may release a whole 1 GiB chunk at once.
    let mut decoded = vec![0u8; MIB + 128 * 1024];
    let mut pending = Vec::new();
    let mut produced = 0usize;
    let mut compressed = 0usize;

    for step in 0..FULL_CHUNKS {
        let end = if step + 1 == FULL_CHUNKS {
            EndDirective::End
        } else {
            EndDirective::Continue
        };
        let mut frame_piece = Vec::new();
        feed(&mut encoder, &data, &mut output, end, &mut frame_piece)
            .unwrap_or_else(|error| panic!("кусок {}: {error}", step + 1));
        compressed += frame_piece.len();
        pending.extend_from_slice(&frame_piece);

        loop {
            let (read, written) = decoder
                .decode_from_to(&pending, &mut decoded)
                .unwrap_or_else(|error| panic!("распаковка шага {}: {error}", step + 1));
            pending.drain(..read);
            if written == 0 {
                break;
            }
            for (offset, byte) in decoded[..written].iter().enumerate() {
                let expected = data[(produced + offset) % data.len()];
                assert_eq!(
                    expected,
                    *byte,
                    "шаг {}, байт {} источника",
                    step + 1,
                    produced + offset
                );
            }
            produced += written;
        }
        eprintln!(
            "large-dictionary full: шаг {}/{} — {} Б источника, {} Б кадра, {} с",
            step + 1,
            FULL_CHUNKS,
            produced,
            compressed,
            start.elapsed().as_secs()
        );
    }

    while !pending.is_empty() {
        let (read, written) = decoder
            .decode_from_to(&pending, &mut decoded)
            .expect("хвост кадра");
        pending.drain(..read);
        if read == 0 && written == 0 {
            break;
        }
        for (offset, byte) in decoded[..written].iter().enumerate() {
            assert_eq!(
                data[(produced + offset) % data.len()],
                *byte,
                "хвост, байт {} источника",
                produced + offset
            );
        }
        produced += written;
    }
    assert!(decoder.is_finished(), "кадр не завершён");
    loop {
        let drained = decoder.drain_decoded(&mut decoded).expect("дренаж хвоста");
        if drained == 0 {
            break;
        }
        for (offset, byte) in decoded[..drained].iter().enumerate() {
            assert_eq!(
                data[(produced + offset) % data.len()],
                *byte,
                "дренаж, байт {} источника",
                produced + offset
            );
        }
        produced += drained;
    }
    assert_eq!(
        FULL_CHUNK * FULL_CHUNKS,
        produced,
        "распаковано не весь источник"
    );
    eprintln!(
        "large-dictionary full: {} Б источника, {} Б кадра, {} с",
        produced,
        compressed,
        start.elapsed().as_secs()
    );
}
