// Sequences read back out of already-compressed frames.
//
// Why this exists next to `seqdump`: `seqdump` reports what the encoder decided, and the
// reference's `ZSTD_generateSequences` reports what its own collector decided. On inputs where the
// post-block splitter is active those two disagree even when the frames are identical byte for
// byte, because the collector switches the splitter off and merges adjacent sequences. So the
// reference's list is not an oracle for a frame, and a comparison against it fails for reasons a
// decoder cannot see.
//
// This tool reads the frame itself, through the port's decoder, and prints the sequences in the
// same three columns. Diffing `seqdump` against `seqdecode` on the same frame asks the question
// that matters: does the stream the encoder claims it emitted match the stream the decoder finds?
//
//   cargo run --release --features instrumentation -p ruzstd --example seqdecode -- <frame.zst>...
//
// With `DECOMP_OUT` set to a directory, the decoded bytes are written as `<stem>.raw`, so the
// caller can check that the frame decodes back to the input it came from.

use std::env;
use std::fs;
use std::io::Read;
use std::path::Path;

use ruzstd::decoding::{decseqdump, Dictionary, FrameDecoder, StreamingDecoder};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: seqdecode <frame.zst>...");
        std::process::exit(2);
    }
    let outdir = env::var("DECOMP_OUT").ok();
    let positional = env::var("SEQ_POS").is_ok();

    for path in &args {
        let frame = fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {}", path, e));
        // `DICT`: a frame written with `-D` names a dictionary id and needs the formatted file
        // to decode. Read it through the same parser a decoder caller uses.
        let dict = std::env::var("DICT").ok().map(|path| {
            let raw = fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {}", path, e));
            Dictionary::decode_dict(&raw).unwrap_or_else(|e| panic!("cannot parse {}: {}", path, e))
        });
        // `PATCH_FROM`: the frame was written with `--patch-from`, so its history is a raw
        // prefix that the decoder has to be handed before the first frame is initialised.
        let mut decoder = match std::env::var("PATCH_FROM") {
            Ok(prefix_path) => {
                let content = fs::read(&prefix_path)
                    .unwrap_or_else(|e| panic!("cannot read {}: {}", prefix_path, e));
                let mut frame_decoder = FrameDecoder::new();
                frame_decoder
                    .add_dict(Dictionary::from_raw_content(content))
                    .unwrap_or_else(|e| panic!("cannot attach {}: {}", prefix_path, e));
                StreamingDecoder::new_with_decoder(frame.as_slice(), frame_decoder)
                    .unwrap_or_else(|e| panic!("cannot start a decoder on {}: {}", path, e))
            }
            Err(_) => {
                let mut frame_decoder = FrameDecoder::new();
                if let Some(dict) = dict {
                    frame_decoder
                        .add_dict(dict)
                        .unwrap_or_else(|e| panic!("cannot attach dictionary: {}", e));
                }
                StreamingDecoder::new_with_decoder(frame.as_slice(), frame_decoder)
                    .unwrap_or_else(|e| panic!("cannot start a decoder on {}: {}", path, e))
            }
        };
        let mut decoded = Vec::new();
        // The dump is global to the process, so it is drained after every frame; a single drain at
        // the end would mix the sequences of neighbouring frames.
        Read::read_to_end(&mut decoder, &mut decoded)
            .unwrap_or_else(|e| panic!("cannot decode {}: {}", path, e));

        let mut text = String::new();
        for (pos, literals, offset, match_len) in decseqdump::take() {
            // Tail literals are a *positional* instrument: a block's last literals never become a
            // sequence, and this dump's three-column form is compared against `seqdump`'s own
            // columns by `scripts/frameparity.sh`, whose filter drops `seqdump`'s placeholder row.
            // Emitting a tail row here would appear only on this side and break that comparison, so
            // the three-column form stays exactly as it was.
            let tail = match_len > 0 && offset == 0;
            if positional {
                if tail {
                    text.push_str(&format!("{pos} tail {match_len}\n"));
                } else {
                    text.push_str(&format!("{pos} {literals} {offset} {match_len}\n"));
                }
            } else if !tail {
                text.push_str(&format!("{literals} {offset} {match_len}\n"));
            }
        }
        print!("{text}");

        if let Some(dir) = &outdir {
            fs::create_dir_all(dir).expect("create output directory");
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("frame");
            let stem = name.strip_suffix(".zst").unwrap_or(name);
            fs::write(format!("{dir}/{stem}.raw"), &decoded).expect("write decoded bytes");
        }
    }
}
