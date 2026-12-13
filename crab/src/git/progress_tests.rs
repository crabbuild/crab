use super::*;

#[test]
fn concurrent_uploads_have_distinct_rows_and_drop_removes_only_the_owner() {
    let progress = NativePushProgress::new(true, true, false);
    progress.set_upload_totals(2, 200);
    progress.mark_upload_totals_final();
    progress.set_phase(NativePushProgress::PHASE_UPLOADING);
    let first = progress.track_upload(UploadKind::Xorb, "aaaa111111", 100);
    let _second = progress.track_upload(UploadKind::Xorb, "bbbb222222", 100);
    let lines = progress.render_terminal_lines(120, 24, Duration::from_secs(2));
    assert!(
        ["xorb aaaa111111", "xorb bbbb222222"]
            .iter()
            .all(|name| lines.iter().any(|line| line.contains(name))),
        "{lines:?}"
    );
    drop(first);
    let lines = progress.render_terminal_lines(120, 24, Duration::from_secs(2));
    assert!(
        !lines.iter().any(|line| line.contains("aaaa111111"))
            && lines.iter().any(|line| line.contains("bbbb222222")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn cancelling_an_upload_removes_its_activity_row() {
    let progress = Arc::new(NativePushProgress::new(true, false, false));
    let (ready, started) = tokio::sync::oneshot::channel();
    let reporter = Arc::clone(&progress);
    let upload = tokio::spawn(async move {
        let _guard = reporter.track_upload(UploadKind::Xorb, "cancelled", 100);
        let _ = ready.send(());
        std::future::pending::<()>().await;
    });
    started.await.unwrap();
    upload.abort();
    assert!(upload.await.unwrap_err().is_cancelled());
    assert!(progress.active_uploads.lock().unwrap().is_empty());
}

#[test]
fn rich_frames_fit_terminal_height_and_summarize_hidden_workers() {
    let progress = NativePushProgress::new(true, true, false);
    progress.set_phase(NativePushProgress::PHASE_UPLOADING);
    let _uploads = (0..16)
        .map(|id| progress.track_upload(UploadKind::Xorb, &format!("{id:010x}"), 100))
        .collect::<Vec<_>>();
    for width in [20, 40, 80, 120] {
        for height in [2, 4, 8, 24] {
            let lines = progress.render_terminal_lines(width, height, Duration::from_secs(2));
            assert!(
                lines.len() <= height
                    && lines
                        .iter()
                        .all(|line| console::measure_text_width(line) <= width),
                "{width}x{height}: {lines:?}"
            );
            if height >= 4 && width >= 40 {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.contains("more uploads in flight")),
                    "{lines:?}"
                );
            }
        }
    }
}

#[test]
fn transfer_categories_keep_independent_counts_and_colors() {
    let progress = NativePushProgress::new(true, true, false);
    progress.set_upload_totals(2, 200);
    progress.mark_upload_totals_final();
    progress.inc_upload_xorb(100);
    progress.set_meta_total(4);
    progress.inc_meta();
    progress.set_git_upload_totals(1, 0, 300);
    progress.begin_git_upload();
    let lines = progress.render_terminal_lines(120, 24, Duration::from_secs(2));
    for (label, fraction, color) in [
        ("Xet xorbs", "50%", "36m"),
        ("Shards", "25%", "35m"),
        ("Capsule", "0%", "33m"),
    ] {
        assert!(
            lines.iter().any(|line| line.contains(label)
                && line.contains(fraction)
                && line.contains(color)),
            "{lines:?}"
        );
    }
}

#[test]
fn compact_frames_fit_narrow_and_wide_terminals() {
    for width in [1, 12, 20, 40, 80, 120] {
        for color in [false, true] {
            let progress = NativePushProgress::new(true, color, true);
            progress.set_upload_totals(4, 400_000_000);
            progress.inc_upload_xorb(100_000_000);
            progress.set_phase(NativePushProgress::PHASE_UPLOADING);
            let lines = progress.render_terminal_lines(width, 24, Duration::from_secs(12));
            assert!(
                lines
                    .iter()
                    .all(|line| console::measure_text_width(line) <= width),
                "width={width}, color={color}: {lines:?}"
            );
        }
    }
}

#[test]
fn transfer_completion_requires_bytes_and_object_acknowledgements() {
    let progress = NativePushProgress::new(true, false, false);
    progress.set_upload_totals(2, 200);
    progress.add_upload_bytes(200);
    progress.inc_upload_xorb_bytes_already_reported();
    progress.set_phase(NativePushProgress::PHASE_UPLOADING);
    let lines = progress.render_terminal_lines(80, 24, Duration::from_secs(2));
    let bar = lines[1]
        .split_whitespace()
        .find(|word| word.chars().all(|c| matches!(c, '#' | '-')))
        .unwrap();
    assert!(!lines[1].contains("100%") && bar.contains('-'), "{lines:?}");
}

#[test]
fn transfer_percentage_follows_bytes_for_unequal_objects() {
    let progress = NativePushProgress::new(true, false, false);
    progress.set_upload_totals(2, 1000);
    progress.inc_upload_xorb(900);
    progress.set_phase(NativePushProgress::PHASE_UPLOADING);
    let lines = progress.render_terminal_lines(80, 24, Duration::from_secs(2));
    assert!(lines[1].contains("90%"), "{lines:?}");
}

#[test]
fn verified_reuse_is_excluded_from_transfer_totals() {
    let progress = NativePushProgress::new(true, false, false);
    progress.plan_upload(100);
    progress.plan_upload(200);
    progress.finish_upload(100, 0);
    progress.finish_upload(200, 200);
    progress.set_phase(NativePushProgress::PHASE_UPLOADING);
    let payload = progress.build_jsonl_progress_payload().unwrap();
    assert_eq!(
        (
            payload.current,
            payload.total,
            payload.bytes,
            payload.total_bytes
        ),
        (1, 1, 200, 200)
    );
}

#[test]
fn publishing_refs_stays_active_after_payload_transfer_completes() {
    let progress = NativePushProgress::new(true, false, false);
    progress.set_git_upload_totals(1, 0, 100);
    progress.begin_git_upload();
    progress.add_git_upload_bytes(100);
    progress.finish_git_pack_body();
    let lines = progress.render_terminal_lines(80, 24, Duration::from_secs(2));
    assert!(
        lines[0].contains("Publishing refs") && !lines[1].contains("100%"),
        "{lines:?}"
    );
}

#[test]
fn streaming_uploads_do_not_guess_a_percentage() {
    let progress = NativePushProgress::new(true, false, false);
    progress.plan_upload(100);
    progress.inc_upload_xorb(100);
    progress.begin_push_preparation();
    let lines = progress.render_terminal_lines(80, 24, Duration::from_secs(2));
    assert!(
        lines[1].contains("uploaded") && !lines[1].contains('%'),
        "{lines:?}"
    );
}

#[test]
fn finished_frames_replace_the_spinner_with_the_actual_outcome() {
    for (succeeded, label) in [(true, "+ Push complete"), (false, "! Push stopped")] {
        let progress = NativePushProgress::new(true, false, false);
        progress.set_phase(NativePushProgress::PHASE_FINALIZING);
        progress.add_upload_bytes(1024);
        progress.finish(succeeded);
        let lines = progress.render_terminal_lines(80, 24, Duration::from_secs(2));
        assert!(
            lines[0].starts_with(label) && lines[1].contains("1.0 KiB uploaded"),
            "{lines:?}"
        );
    }
}

// -- render_bar ----------------------------------------------------------

#[test]
fn render_bar_zero_percent_no_color() {
    let bar = render_bar(0.0, 30, false);
    assert_eq!(bar, "------------------------------");
}

#[test]
fn render_bar_fifty_percent_no_color() {
    let bar = render_bar(0.5, 30, false);
    assert_eq!(bar, "###############---------------");
}

#[test]
fn render_bar_hundred_percent_no_color() {
    let bar = render_bar(1.0, 30, false);
    assert_eq!(bar, "##############################");
}

#[test]
fn render_bar_zero_percent_with_color() {
    let bar = render_bar(0.0, 30, true);
    assert_eq!(
        bar,
        format!("\x1b[32m{}\x1b[90m{}\x1b[0m", "", "░".repeat(30),)
    );
}

#[test]
fn render_bar_hundred_percent_with_color() {
    let bar = render_bar(1.0, 30, true);
    assert_eq!(
        bar,
        format!("\x1b[32m{}\x1b[90m{}\x1b[0m", "█".repeat(30), "",)
    );
}

#[test]
fn render_bar_clamps_above_one() {
    let bar = render_bar(1.5, 30, false);
    assert_eq!(bar, "##############################");
}

#[test]
fn render_bar_clamps_below_zero() {
    let bar = render_bar(-0.5, 30, false);
    assert_eq!(bar, "------------------------------");
}

#[test]
fn render_bar_zero_width() {
    assert_eq!(render_bar(0.5, 0, false), "");
    assert_eq!(render_bar(0.5, 0, true), "\x1b[32m\x1b[90m\x1b[0m");
}

// -- format_bytes --------------------------------------------------------

#[test]
fn format_bytes_zero() {
    assert_eq!(format_bytes(0), "0 B");
}

#[test]
fn format_bytes_bytes() {
    assert_eq!(format_bytes(512), "512 B");
}

#[test]
fn format_bytes_kib() {
    assert_eq!(format_bytes(2048), "2.0 KiB");
}

#[test]
fn format_bytes_mib() {
    assert_eq!(format_bytes(10 * 1024 * 1024), "10.0 MiB");
}

#[test]
fn format_bytes_gib() {
    assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
}

// -- format_rate ---------------------------------------------------------

#[test]
fn format_rate_bytes_per_sec() {
    assert_eq!(format_rate(500.0), "500 B/s");
}

#[test]
fn format_rate_kib_per_sec() {
    assert_eq!(format_rate(2048.0), "2.0 KiB/s");
}

#[test]
fn format_rate_mib_per_sec() {
    assert_eq!(format_rate(10.0 * 1024.0 * 1024.0), "10.0 MiB/s");
}

#[test]
fn format_rate_gib_per_sec() {
    assert_eq!(format_rate(2.0 * 1024.0 * 1024.0 * 1024.0), "2.0 GiB/s");
}

// -- is_tty --------------------------------------------------------------

#[test]
fn is_tty_returns_bool() {
    // In test harness stderr is typically not a TTY.
    let result = is_tty();
    assert!(!result || result); // just verify it returns without panic
}

// -- NativePushProgress --------------------------------------------------

#[test]
fn native_push_progress_new_stores_flags() {
    let p = NativePushProgress::new(true, false, true);
    assert!(p.is_enabled());
    assert!(!p.use_color());
    assert!(p.is_verbose());
}

#[test]
fn native_push_progress_counters_start_at_zero() {
    let p = NativePushProgress::new(true, true, false);
    assert_eq!(p.phase(), 0);
    assert_eq!(p.pack_files_total.load(Relaxed), 0);
    assert_eq!(p.pack_files_done.load(Relaxed), 0);
    assert_eq!(p.pack_xorbs_produced.load(Relaxed), 0);
    assert_eq!(p.pack_bytes_total.load(Relaxed), 0);
    assert_eq!(p.pack_bytes_done.load(Relaxed), 0);
    assert_eq!(p.upload_xorbs_total.load(Relaxed), 0);
    assert_eq!(p.upload_xorbs_done.load(Relaxed), 0);
    assert_eq!(p.upload_bytes_total.load(Relaxed), 0);
    assert_eq!(p.upload_bytes_done.load(Relaxed), 0);
    assert!(!p.upload_totals_final.load(Relaxed));
    assert_eq!(p.meta_total.load(Relaxed), 0);
    assert_eq!(p.meta_done.load(Relaxed), 0);
}

#[test]
fn native_push_progress_disabled_by_default_when_not_enabled() {
    let p = NativePushProgress::new(false, false, false);
    assert!(!p.is_enabled());
    assert!(!p.use_color());
    assert!(!p.is_verbose());
}

// -- Phase constants and set_phase ---------------------------------------

#[test]
fn set_phase_updates_phase() {
    let p = NativePushProgress::new(true, false, false);
    assert_eq!(p.phase(), 0);
    p.set_phase(NativePushProgress::PHASE_PACKING);
    assert_eq!(p.phase(), NativePushProgress::PHASE_PACKING);
    p.set_phase(NativePushProgress::PHASE_STREAMING);
    assert_eq!(p.phase(), NativePushProgress::PHASE_STREAMING);
}

#[test]
fn phase_constants_are_distinct() {
    let phases = [
        NativePushProgress::PHASE_DISCOVERING,
        NativePushProgress::PHASE_PACKING,
        NativePushProgress::PHASE_UPLOADING,
        NativePushProgress::PHASE_STREAMING,
        NativePushProgress::PHASE_METADATA,
        NativePushProgress::PHASE_GIT_PACKING,
        NativePushProgress::PHASE_GIT_VERIFYING,
        NativePushProgress::PHASE_GIT_UPLOADING,
        NativePushProgress::PHASE_GIT_PUBLISHING,
        NativePushProgress::PHASE_FINALIZING,
    ];
    for (i, a) in phases.iter().enumerate() {
        for (j, b) in phases.iter().enumerate() {
            if i != j {
                assert_ne!(a, b);
            }
        }
    }
}

#[test]
fn git_pack_lifecycle_distinguishes_local_and_remote_work() {
    let p = NativePushProgress::new(true, false, false);
    p.begin_git_pack();
    assert_eq!(p.phase(), NativePushProgress::PHASE_GIT_PACKING);

    p.set_git_upload_totals(1, 10, 2048);
    assert_eq!(p.phase(), NativePushProgress::PHASE_GIT_VERIFYING);

    p.begin_git_upload();
    assert_eq!(p.phase(), NativePushProgress::PHASE_GIT_UPLOADING);

    p.finish_git_pack_body();
    assert_eq!(p.phase(), NativePushProgress::PHASE_GIT_PUBLISHING);

    p.finish_git_objects();
    assert_eq!(p.phase(), NativePushProgress::PHASE_FINALIZING);
    let payload = p
        .build_jsonl_progress_payload()
        .expect("finalizing payload");
    assert_eq!(payload.operation, "finalizing_push");
}

#[test]
fn git_upload_jsonl_uses_distinct_operation() {
    let p = NativePushProgress::new(true, false, false);
    p.set_git_upload_totals(1, 10, 2048);
    p.begin_git_upload();
    p.add_git_upload_bytes(1024);

    let payload = p
        .build_jsonl_progress_payload()
        .expect("Git upload payload");

    assert_eq!(payload.operation, "uploading_git_objects");
    assert_eq!(payload.current, 0);
    assert_eq!(payload.total, 1);
    assert_eq!(payload.bytes, 1024);
    assert_eq!(payload.total_bytes, 2048);
}

#[test]
fn streaming_jsonl_omits_total_until_producer_closes() {
    let p = NativePushProgress::new(true, false, false);
    p.set_phase(NativePushProgress::PHASE_STREAMING);
    p.set_upload_totals(17, 17 * 64 * 1024 * 1024);
    p.inc_upload_xorb(64 * 1024 * 1024);

    let streaming = p.build_jsonl_progress_payload().expect("streaming payload");
    assert_eq!(streaming.current, 1);
    assert_eq!(streaming.total, 0);
    assert_eq!(streaming.total_bytes, 0);

    p.mark_upload_totals_final();
    let final_total = p.build_jsonl_progress_payload().expect("final payload");
    assert_eq!(final_total.total, 17);
    assert_eq!(final_total.total_bytes, 17 * 64 * 1024 * 1024);
}

#[test]
fn tty_frame_rewrites_two_lines_without_walking_up_screen() {
    let mut output = Vec::new();
    let mut prev_lines = 0;
    render_tty_frame(
        &mut output,
        &["packing 0".to_owned(), "uploading 0".to_owned()],
        &mut prev_lines,
    );
    output.clear();

    render_tty_frame(
        &mut output,
        &["packing 1".to_owned(), "uploading 1".to_owned()],
        &mut prev_lines,
    );

    assert_eq!(output, b"\x1b[A\r\x1b[2Kpacking 1\n\r\x1b[2Kuploading 1");
    assert_eq!(prev_lines, 2);
}

#[test]
fn tty_frame_rewrites_one_line_without_moving_vertically() {
    let mut output = Vec::new();
    let mut prev_lines = 0;
    render_tty_frame(&mut output, &["uploading 0".to_owned()], &mut prev_lines);
    output.clear();

    render_tty_frame(&mut output, &["uploading 1".to_owned()], &mut prev_lines);

    assert_eq!(output, b"\r\x1b[2Kuploading 1");
    assert_eq!(prev_lines, 1);
}

#[test]
fn tty_frame_clears_rows_removed_by_phase_transition() {
    let mut output = Vec::new();
    let mut prev_lines = 0;
    render_tty_frame(
        &mut output,
        &["packing".to_owned(), "uploading".to_owned()],
        &mut prev_lines,
    );
    output.clear();

    render_tty_frame(&mut output, &["metadata".to_owned()], &mut prev_lines);

    assert_eq!(output, b"\x1b[A\r\x1b[2Kmetadata\n\r\x1b[2K\x1b[A");
    assert_eq!(prev_lines, 1);
}

#[test]
fn tty_frame_empty_state_clears_all_previous_rows() {
    let mut output = Vec::new();
    let mut prev_lines = 0;
    render_tty_frame(
        &mut output,
        &["packing".to_owned(), "uploading".to_owned()],
        &mut prev_lines,
    );
    output.clear();

    render_tty_frame(&mut output, &[], &mut prev_lines);

    assert_eq!(output, b"\x1b[A\r\x1b[2K\n\r\x1b[2K");
    assert_eq!(prev_lines, 0);
}

// -- start_ticker --------------------------------------------------------

#[tokio::test]
async fn start_ticker_returns_none_when_disabled() {
    let p = Arc::new(NativePushProgress::new(false, false, false));
    assert!(p.start_ticker().is_none());
}

#[tokio::test]
async fn start_ticker_respects_tty_detection() {
    // When stderr is a TTY, the ticker starts; when not, it returns None.
    // Both outcomes are valid depending on the test environment.
    let p = Arc::new(NativePushProgress::new(true, false, false));
    let result = p.start_ticker();
    if NativePushProgress::live_terminal() {
        // TTY environment: ticker should start.
        let (handle, cancel) = result.expect("ticker should start on TTY");
        cancel.cancel();
        let _ = handle.await;
    } else {
        // Non-TTY environment (CI, piped): ticker should not start.
        assert!(result.is_none());
    }
}

// -- reset_rate_window ---------------------------------------------------

#[test]
fn inc_upload_xorb_feeds_speed_tracker() {
    // Sanity check that repeated upload notifications update the cumulative
    // byte counter and feed the EWMA tracker without panicking. Rates stay
    // None until `min_observations` is reached; the tracker clamps the
    // first elapsed to the half-life.
    let p = NativePushProgress::new(true, false, false);
    p.inc_upload_xorb(1024);
    p.inc_upload_xorb(2048);
    assert_eq!(p.upload_bytes_done.load(Relaxed), 3072);
    assert_eq!(p.upload_xorbs_done.load(Relaxed), 2);
}

// -- ProgressBackend / HelperProgress::with_mode -------------------------

#[test]
fn helper_progress_new_preserves_legacy_behavior() {
    let mut buf = Vec::new();
    let mut hp = HelperProgress::new(&mut buf, true);
    hp.report_fetch_progress(3, 10).unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("Fetching objects: 3/10"));
}

#[test]
fn helper_progress_disabled_is_silent() {
    let mut buf = Vec::new();
    let mut hp = HelperProgress::new(&mut buf, false);
    hp.report_fetch_progress(1, 5).unwrap();
    hp.report_push_progress(2, 8).unwrap();
    hp.report_transfer_percent("Upload", 50).unwrap();
    assert!(buf.is_empty());
}

#[test]
fn with_mode_json_selects_silent_backend() {
    let hp = HelperProgress::with_mode(OutputMode::Json, None);
    assert!(!hp.is_enabled());
    assert!(matches!(hp.backend, ProgressBackend::Silent));
}

#[test]
fn with_mode_text_selects_tty_or_line() {
    let hp = HelperProgress::with_mode(OutputMode::Text, None);
    assert!(hp.is_enabled());
    // In CI (non-TTY) we get Line; in a terminal we get Tty.
    assert!(matches!(
        hp.backend,
        ProgressBackend::Tty { .. } | ProgressBackend::Line { .. }
    ));
}

#[test]
fn with_mode_jsonl_with_stream_selects_jsonl_backend() {
    use crate::core::output::JsonlStream;
    use std::io;

    let stream = Arc::new(Mutex::new(JsonlStream::new(
        "test.event",
        "1.0",
        io::stdout(),
    )));
    let hp = HelperProgress::with_mode(OutputMode::Jsonl, Some(stream));
    assert!(hp.is_enabled());
    assert!(matches!(hp.backend, ProgressBackend::Jsonl { .. }));
}

#[test]
fn with_mode_jsonl_without_stream_selects_silent() {
    let hp = HelperProgress::with_mode(OutputMode::Jsonl, None);
    assert!(hp.is_enabled());
    assert!(matches!(hp.backend, ProgressBackend::Silent));
}

#[test]
fn silent_backend_report_methods_are_noop() {
    let mut hp = HelperProgress::with_mode(OutputMode::Json, None);
    // All methods should succeed without writing anything.
    assert!(hp.report_fetch_progress(1, 5).is_ok());
    assert!(hp.report_push_progress(2, 8).is_ok());
    assert!(hp.report_transfer_percent("Upload", 50).is_ok());
}

// -- NativePushProgress::with_mode ---------------------------------------

#[test]
fn native_with_mode_json_selects_silent() {
    let p = NativePushProgress::with_mode(false, false, OutputMode::Json, None);
    assert!(!p.is_enabled());
    assert!(matches!(p.backend, ProgressBackend::Silent));
}

#[test]
fn native_with_mode_text_selects_tty_or_line() {
    let p = NativePushProgress::with_mode(false, false, OutputMode::Text, None);
    assert!(p.is_enabled());
    assert!(matches!(
        p.backend,
        ProgressBackend::Tty { .. } | ProgressBackend::Line { .. }
    ));
}

#[test]
fn native_with_mode_jsonl_with_stream_selects_jsonl() {
    use crate::core::output::JsonlStream;
    use std::io;

    let stream = Arc::new(Mutex::new(JsonlStream::new(
        "push.event",
        "1.0",
        io::stdout(),
    )));
    let p = NativePushProgress::with_mode(false, false, OutputMode::Jsonl, Some(stream));
    assert!(p.is_enabled());
    assert!(matches!(p.backend, ProgressBackend::Jsonl { .. }));
}

#[test]
fn native_with_mode_jsonl_without_stream_selects_silent() {
    let p = NativePushProgress::with_mode(false, false, OutputMode::Jsonl, None);
    assert!(p.is_enabled());
    assert!(matches!(p.backend, ProgressBackend::Silent));
}

#[test]
fn native_new_initializes_backend_based_on_tty() {
    let p = NativePushProgress::new(true, false, false);
    // In CI (non-TTY) we get Tty or Line; when disabled we get Silent.
    assert!(matches!(
        p.backend,
        ProgressBackend::Tty { .. } | ProgressBackend::Line { .. }
    ));

    let p_disabled = NativePushProgress::new(false, false, false);
    assert!(matches!(p_disabled.backend, ProgressBackend::Silent));
}
