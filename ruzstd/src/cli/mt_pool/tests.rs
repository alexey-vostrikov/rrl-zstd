#[test]
fn all_jobs_run_and_are_written_in_job_order() {
    let _guard = pool_lock();
    let len = 16 * JOB + 37;
    let src = source(len);
    let config = job_config(len, false);
    let expected = expected_frame(&config, &src, JOB, OVERLAP);
    for workers in [1, 2, 4] {
        let source = src.clone();
        let frame = expected.clone();
        let (out, result) = within("job order", 30, move || {
            let mut out = Recorder::default();
            let result = compress(
                &source,
                &job_config(len, false),
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: false,
                    source_size: None,
                },
                &mut out,
            );
            (out, result)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            out.bytes, frame,
            "workers={}: the frame is not the jobs in job order",
            workers
        );
        assert_eq!(
            decode(&out.bytes).expect("the frame must decode"),
            src,
            "workers={}: the frame is missing part of the source",
            workers
        );
    }
}
#[test]
fn a_full_pipeline_does_not_deadlock() {
    let _guard = pool_lock();
    let len = 16 * JOB + 37;
    for workers in [1, 2, 4] {
        let src = source(len);
        let (result, bytes) = within("full pipeline", 30, move || {
            let config = job_config(len, true);
            let mut reader = Dribble { data: &src, at: 0 };
            let mut sink = YieldingSink::default();
            let result = compress_mt(
                &config,
                &mut reader,
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: true,
                    source_size: None,
                },
                &mut sink,
            );
            (result, sink.recorder.bytes)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            decode(&bytes).expect("the frame must decode"),
            source(len),
            "workers={}: the frame is missing part of the source",
            workers
        );
    }
}
#[test]
fn zero_workers_is_refused_without_panicking_or_hanging() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let result = within("workers = 0", 10, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: 0,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    let error = result.expect_err("workers = 0 must be refused");
    assert!(
        error.contains("worker"),
        "the refusal must name the worker count: {}",
        error
    );
}
#[test]
fn zero_job_size_is_refused_without_panicking_or_hanging() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let result = within("job size = 0", 10, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: 0,
                overlap: 0,
                workers: 1,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    let error = result.expect_err("job_size = 0 must be refused");
    assert!(
        error.contains("job size"),
        "the refusal must name the job size: {}",
        error
    );
}
#[test]
fn an_absurd_worker_count_is_clamped_not_a_panic() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let config = job_config(len, false);
    let mut one = Recorder::default();
    compress(
        &src,
        &config,
        MtOptions {
            job_size: JOB,
            overlap: OVERLAP,
            workers: 1,
            frame_checksum: false,
            source_size: Some(len as u64),
        },
        &mut one,
    )
    .expect("one worker");
    let result = within("worker count overflow", 30, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: usize::MAX,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    assert_eq!(
        result.expect("a huge worker count must be clamped"),
        one.bytes,
        "a clamped count must write the same frame"
    );
}
#[test]
fn the_pool_has_exactly_the_requested_workers() {
    let _guard = pool_lock();
    let len = 16 * JOB;
    let src = source(len);
    for workers in [1, 2, 4] {
        let source = src.clone();
        let (seen, result) = within("pool width", 30, move || {
            let config = job_config(len, false);
            let mut sink = SamplingSink {
                recorder: Recorder::default(),
                seen: None,
                want: workers,
            };
            let mut reader = io::Cursor::new(&source[..]);
            let result = compress_mt(
                &config,
                &mut reader,
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: false,
                    source_size: None,
                },
                &mut sink,
            );
            (sink.seen, result)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            seen,
            Some(workers),
            "workers={}: the pool must have exactly that many live zstd-job threads",
            workers
        );
    }
}
#[test]
fn a_sink_failure_is_an_error_and_not_a_frame() {
    let _guard = pool_lock();
    let len = 16 * JOB;
    let src = source(len);
    let expected = src.clone();
    let (result, partial) = within("sink failure", 30, move || {
        let config = job_config(len, true);
        let mut sink = FailingSink {
            bytes: Vec::new(),
            writes: 0,
        };
        let mut reader = io::Cursor::new(&src[..]);
        let result = compress_mt(
            &config,
            &mut reader,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: 4,
                frame_checksum: true,
                source_size: None,
            },
            &mut sink,
        );
        (result, sink.bytes)
    });
    let error = result.expect_err("a failed write must not be reported as success");
    assert!(!error.is_empty(), "the error must say what failed");
    assert_ne!(
        decode(&partial).ok().as_deref(),
        Some(expected.as_slice()),
        "a cancelled run must not look like a complete frame"
    );
}
