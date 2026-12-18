use super::aggregate::*;
use super::sqlite::*;
use super::wire::*;
use super::*;
use std::fs;

fn classify_live_step_status(step_status: Option<i64>, blob: &[u8]) -> StatsCallStatus {
    let has_error = !matches!(parse_outer_blob(blob), Ok(ref p) if !p.has_error);
    classify_step_status_from_flag(step_status, has_error)
}

fn decode_generation_event(blob: &[u8], step_ts: Option<i64>) -> Option<GenerationEvent> {
    let parsed = parse_outer_blob(blob).ok()?;
    if !parsed.wrapped_valid {
        return None;
    }
    let partial = build_partial_generation_event(&parsed.wrapped)?;
    let timestamp_seconds = partial.embedded_ts.or(step_ts)?;
    Some(GenerationEvent {
        model: partial.model,
        uncached_input_tokens: partial.uncached_input_tokens,
        output_tokens: partial.output_tokens,
        cached_tokens: partial.cached_tokens,
        total_tokens: partial.total_tokens,
        timestamp_seconds,
    })
}

fn vi(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let next = (value & 0x7f) as u8;
        value >>= 7;
        bytes.push(if value == 0 { next } else { next | 0x80 });
        if value == 0 {
            return bytes;
        }
    }
}

fn pb_varint(number: u32, value: u64) -> Vec<u8> {
    [vi(u64::from(number) << 3), vi(value)].concat()
}

fn pb_bytes(number: u32, value: &[u8]) -> Vec<u8> {
    [
        vi((u64::from(number) << 3) | 2),
        vi(value.len() as u64),
        value.to_vec(),
    ]
    .concat()
}

fn make_gen_blob(
    sys_in: u64,
    user_in: u64,
    out_tok: u64,
    cached_tok: u64,
    embedded_ts: Option<u64>,
    model_id: &str,
    label: Option<&str>,
) -> Vec<u8> {
    let mut usage = Vec::new();
    usage.extend(pb_varint(1, sys_in));
    usage.extend(pb_varint(2, user_in));
    usage.extend(pb_varint(3, out_tok));
    usage.extend(pb_varint(5, cached_tok));

    let mut wrapped = pb_bytes(4, &usage);
    if let Some(ts) = embedded_ts {
        let ts_msg = pb_varint(1, ts);
        let timing = pb_bytes(4, &ts_msg);
        wrapped.extend(pb_bytes(9, &timing));
    }
    if !model_id.is_empty() {
        wrapped.extend(pb_bytes(19, model_id.as_bytes()));
    }
    if let Some(lbl) = label {
        wrapped.extend(pb_bytes(21, lbl.as_bytes()));
    }
    pb_bytes(1, &wrapped)
}

fn open_archive_db(app_dir: &Path, with_pk: bool) -> Connection {
    let conn = Connection::open(app_dir.join("token_usage_archive.db")).unwrap();
    let pk = if with_pk {
        ", PRIMARY KEY (source_key, generation_idx, ordinal)"
    } else {
        ""
    };
    conn.execute_batch(&format!(
        "CREATE TABLE archived_generations (
            source_key TEXT, generation_idx INTEGER, ordinal INTEGER,
            model TEXT, input_tokens TEXT, output_tokens TEXT, cached_tokens TEXT,
            total_tokens TEXT, timestamp_seconds INTEGER, valid INTEGER, oversized INTEGER{pk}
         );"
    ))
    .unwrap();
    conn
}

fn open_live_db(path: impl AsRef<Path>, preamble_sql: &str) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!(
        "{preamble_sql}\nCREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);"
    ))
    .unwrap();
    conn
}

const STEPS_META_SQL: &str =
    "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);";
const STEPS_STATUS_SQL: &str =
    "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB, status INTEGER);";

fn insert_live_gen(conn: &Connection, idx: i64, data: Option<&[u8]>) {
    conn.execute(
        "INSERT INTO gen_metadata VALUES (?1, ?2)",
        rusqlite::params![idx, data],
    )
    .unwrap();
}

fn insert_live_step(conn: &Connection, idx: i64, meta: Option<&[u8]>, status: Option<i64>) {
    match status {
        Some(st) => conn
            .execute(
                "INSERT INTO steps VALUES (?1, 15, ?2, ?3)",
                rusqlite::params![idx, meta, st],
            )
            .unwrap(),
        None => conn
            .execute(
                "INSERT INTO steps VALUES (?1, 15, ?2)",
                rusqlite::params![idx, meta],
            )
            .unwrap(),
    };
}

#[test]
fn compact_token_formatting_handles_rounding_boundaries_and_commas() {
    assert_eq!(format_compact_tokens(0), "0");
    assert_eq!(format_compact_tokens(999), "999");
    assert_eq!(format_compact_tokens(1_000), "1.0K (1,000)");
    assert_eq!(format_compact_tokens(999_949), "999.9K (999,949)");
    assert_eq!(format_compact_tokens(999_950), "1.0M (999,950)");
    assert_eq!(format_compact_tokens(241_693_282), "241.7M (241,693,282)");
    assert_eq!(format_compact_tokens(999_950_000), "1.0B (999,950,000)");
}

#[test]
fn date_range_resolution_validates_strict_ymd_and_rejects_inverted_bounds_without_echo() {
    let today: jiff::civil::Date = "2026-11-17".parse().unwrap();

    let bad_date = StatsArgs {
        source: Some(CliStatsSource::Cli),
        range: None,
        date: Some("1//0gSUPER_SECRET_DATE_TOKEN".into()),
        from: None,
        to: None,
        recent: None,
        watch: None,
        extra_dirs: Vec::new(),
    };
    let err = resolve_stats_range_spec(&bad_date, today).unwrap_err();
    assert_eq!(err.exit_code.as_i32(), 2);
    assert!(!err.message.contains("SUPER_SECRET_DATE_TOKEN"));

    // Reject non-zero-padded or compact dates
    for invalid in ["2026-1-7", "20261117", "2026-02-29"] {
        let args = StatsArgs {
            source: Some(CliStatsSource::Cli),
            range: None,
            date: Some(invalid.into()),
            from: None,
            to: None,
            recent: None,
            watch: None,
            extra_dirs: Vec::new(),
        };
        assert!(resolve_stats_range_spec(&args, today).is_err());
    }

    // Inverted `--from > --to` returns exit code 2
    let inverted = StatsArgs {
        source: Some(CliStatsSource::Cli),
        range: None,
        date: None,
        from: Some("2026-11-18".into()),
        to: Some("2026-11-17".into()),
        recent: None,
        watch: None,
        extra_dirs: Vec::new(),
    };
    let inv_err = resolve_stats_range_spec(&inverted, today).unwrap_err();
    assert_eq!(inv_err.exit_code.as_i32(), 2);

    // Omitting `--to` defaults to `today`
    let open_to = StatsArgs {
        source: Some(CliStatsSource::Cli),
        range: None,
        date: None,
        from: Some("2026-10-01".into()),
        to: None,
        recent: None,
        watch: None,
        extra_dirs: Vec::new(),
    };
    let resolved = resolve_stats_range_spec(&open_to, today).unwrap();
    assert_eq!(resolved.start_date().unwrap().to_string(), "2026-10-01");
    assert_eq!(resolved.end_date().unwrap().to_string(), "2026-11-17");

    // `--range all`: unbounded `AllTime` preset (`start_date`/`end_date` = `None`, dynamic observed span)
    let parsed_all = crate::cli::args::parse_cli_stats_range("all").unwrap();
    let all_spec = resolve_stats_range_spec(
        &StatsArgs {
            source: Some(CliStatsSource::All),
            range: Some(parsed_all),
            date: None,
            from: None,
            to: None,
            recent: None,
            watch: None,
            extra_dirs: Vec::new(),
        },
        today,
    )
    .unwrap();
    assert_eq!(all_spec, StatsRangeSpec::AllTime);
    assert!(all_spec.start_date().is_none());
    assert!(all_spec.end_date().is_none());
    assert_eq!(all_spec.human_label(), "all");
    let empty_all_dto = serde_json::to_value(all_spec.to_dto()).unwrap();
    assert_eq!(empty_all_dto["kind"], "preset");
    assert_eq!(empty_all_dto["preset"], "all");
    assert!(empty_all_dto["from"].is_null());
    assert!(empty_all_dto["to"].is_null());
    let span_d1: jiff::civil::Date = "2026-09-03".parse().unwrap();
    assert_eq!(
        all_spec.human_label_with_observed(Some((span_d1, today))),
        "all (2026-09-03 .. 2026-11-17)"
    );
    assert_eq!(
        all_spec.human_label_with_observed(Some((today, today))),
        "all (2026-11-17)"
    );

    // Scheme A `<N>d` natural-day resolution (`1 <= N <= 36500`, inclusive of `today`):
    // - `1d` == `today` (`2026-11-17`)
    // - `2d` == `2026-11-16 .. 2026-11-17`
    // - `3d` == `2026-11-15 .. 2026-11-17`
    // - `14d` == `2026-11-04 .. 2026-11-17`
    for (raw, exp_from, exp_to, exp_human, exp_preset) in [
        (
            "today",
            "2026-11-17",
            "2026-11-17",
            "today (2026-11-17)",
            "today",
        ),
        (
            "yesterday",
            "2026-11-16",
            "2026-11-16",
            "yesterday (2026-11-16)",
            "yesterday",
        ),
        ("1d", "2026-11-17", "2026-11-17", "1d (2026-11-17)", "1d"),
        (
            "2d",
            "2026-11-16",
            "2026-11-17",
            "2d (2026-11-16 .. 2026-11-17)",
            "2d",
        ),
        (
            "3d",
            "2026-11-15",
            "2026-11-17",
            "3d (2026-11-15 .. 2026-11-17)",
            "3d",
        ),
        (
            "14d",
            "2026-11-04",
            "2026-11-17",
            "14d (2026-11-04 .. 2026-11-17)",
            "14d",
        ),
        (
            "365d",
            "2025-11-18",
            "2026-11-17",
            "365d (2025-11-18 .. 2026-11-17)",
            "365d",
        ),
    ] {
        let parsed = crate::cli::args::parse_cli_stats_range(raw).unwrap();
        let spec = resolve_stats_range_spec(
            &StatsArgs {
                source: Some(CliStatsSource::Cli),
                range: Some(parsed),
                date: None,
                from: None,
                to: None,
                recent: None,
                watch: None,
                extra_dirs: Vec::new(),
            },
            today,
        )
        .unwrap();
        assert_eq!(spec.start_date().unwrap().to_string(), exp_from);
        assert_eq!(spec.end_date().unwrap().to_string(), exp_to);
        assert_eq!(spec.human_label(), exp_human);
        let dto_val = serde_json::to_value(spec.to_dto()).unwrap();
        assert_eq!(dto_val["preset"], exp_preset);
    }

    for bad_range in ["", "0d", "03d", "-3d", "+3d", "36501d", "7w", "nope"] {
        assert!(
            crate::cli::args::parse_cli_stats_range(bad_range).is_err(),
            "expected {bad_range:?} to be rejected"
        );
    }
}

#[test]
fn synthetic_sqlite_stats_aggregates_tokens_dedupes_archive_and_skips_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    let app_conv = home.join(".gemini/antigravity/conversations");
    fs::create_dir_all(&cli_conv).unwrap();
    fs::create_dir_all(&app_conv).unwrap();

    let tz = jiff::tz::TimeZone::UTC;
    let now = "2026-11-17T18:34:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(tz.clone());
    let ts_today = "2026-11-17T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;
    let ts_yesterday = "2026-11-16T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;

    // 1. Populate CLI conversation DB with 12 generations using embedded timestamp,
    // 1 generation relying on `steps.metadata` fallback timestamp, and 1 yesterday generation.
    let cli_db_path = cli_conv.join("conv1.db");
    let cli_conn = open_live_db(&cli_db_path, STEPS_META_SQL);

    for i in 1..=12_u64 {
        let out_tok = if i <= 6 { 200 * i } else { 400 * i };
        let step_meta = pb_bytes(1, &pb_varint(1, ts_today + i));
        cli_conn
            .execute(
                "INSERT INTO steps VALUES (?1, 15, ?2)",
                rusqlite::params![i as i64, step_meta],
            )
            .unwrap();
        let blob = make_gen_blob(
            100,
            900,
            out_tok,
            4000,
            Some(ts_today + i),
            "gemini-4-carbon-high",
            Some("Gemini 4 Carbon (High)"),
        );
        cli_conn
            .execute(
                "INSERT INTO gen_metadata VALUES (?1, ?2)",
                rusqlite::params![i as i64, blob],
            )
            .unwrap();
    }

    // Generation without embedded timing field: falls back cleanly to `steps.metadata` timestamp!
    let step_meta_fallback = pb_bytes(1, &pb_varint(1, ts_today + 50));
    cli_conn
        .execute(
            "INSERT INTO steps VALUES (100, 15, ?1)",
            rusqlite::params![step_meta_fallback],
        )
        .unwrap();
    let fallback_blob = make_gen_blob(
        50,
        150,
        500,
        800,
        None,
        "claude-sonnet-4-6",
        Some("Claude Sonnet 4.6"),
    );
    insert_live_gen(&cli_conn, 100, Some(&fallback_blob));

    // Yesterday generation: excluded from `today`, included in `3d`
    let step_meta_yest = pb_bytes(1, &pb_varint(1, ts_yesterday));
    cli_conn
        .execute(
            "INSERT INTO steps VALUES (200, 15, ?1)",
            rusqlite::params![step_meta_yest],
        )
        .unwrap();
    let yest_blob = make_gen_blob(
        10,
        90,
        300,
        500,
        Some(ts_yesterday),
        "gemini-4-carbon-high",
        Some("Gemini 4 Carbon (High)"),
    );
    insert_live_gen(&cli_conn, 200, Some(&yest_blob));
    drop(cli_conn);

    // Place a symlink `.db` in CLI conversations pointing to an external DB — MUST be skipped!
    let ext_db = tmp.path().join("external.db");
    let ext_conn = open_live_db(&ext_db, "");
    ext_conn
        .execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(
                999_999,
                999_999,
                999_999,
                0,
                Some(ts_today),
                "evil-symlink-model",
                None
            )],
        )
        .unwrap();
    drop(ext_conn);
    std::os::unix::fs::symlink(&ext_db, cli_conv.join("symlinked.db")).unwrap();

    // 2. Populate App live DB + `token_usage_archive.db` with overlapping `(source_key, generation_idx = 7)`
    let app_db_path = app_conv.join("app1.db");
    let app_conn = open_live_db(&app_db_path, STEPS_META_SQL);
    let app_blob = make_gen_blob(
        200,
        300,
        40,
        500,
        Some(ts_today + 100),
        "gemini-app-model",
        Some("Gemini App Model"),
    );
    app_conn
        .execute("INSERT INTO steps VALUES (1, 15, NULL)", [])
        .unwrap();
    insert_live_gen(&app_conn, 7, Some(&app_blob));
    drop(app_conn);

    let archive_path = home.join(".gemini/antigravity/token_usage_archive.db");
    let arch_conn = Connection::open(&archive_path).unwrap();
    arch_conn
        .execute_batch(
            "CREATE TABLE archived_sources (source_key TEXT PRIMARY KEY, archived_at INTEGER NOT NULL, generation_count INTEGER NOT NULL);
             CREATE TABLE archived_generations (
                source_key TEXT NOT NULL,
                generation_idx INTEGER NOT NULL,
                ordinal INTEGER NOT NULL,
                model TEXT,
                input_tokens TEXT,
                output_tokens TEXT,
                cached_tokens TEXT,
                total_tokens TEXT,
                timestamp_seconds INTEGER,
                valid INTEGER NOT NULL,
                oversized INTEGER NOT NULL,
                PRIMARY KEY (source_key, generation_idx)
             );",
        )
        .unwrap();
    arch_conn
        .execute(
            "INSERT INTO archived_sources VALUES ('antigravity/conversations/app1.db', 1, 1)",
            [],
        )
        .unwrap();
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity/conversations/app1.db', 7, 0, 'Gemini App Model', '500', '40', '500', '1040', ?1, 1, 0)",
            rusqlite::params![(ts_today + 100) as i64],
        )
        .unwrap();
    // Also insert an archived CLI entry into archive.db to verify `--source app` ignores `antigravity-cli/*`!
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity-cli/conversations/conv1.db', 1, 0, 'Gemini 4 Carbon (High)', '1000', '200', '4000', '5200', ?1, 1, 0)",
            rusqlite::params![(ts_today + 1) as i64],
        )
        .unwrap();
    drop(arch_conn);

    let today_spec = StatsRangeSpec::Preset {
        preset: StatsPresetRange::Today,
        from: now.date(),
        to: now.date(),
    };

    // Verify `--source cli`
    let cli_stats = collect_token_stats_at(&home, StatsSource::Cli, &today_spec, &now);
    assert_eq!(cli_stats.databases_scanned, 1);
    assert_eq!(cli_stats.summary.request_count, 13); // 12 embedded-ts + 1 step-ts fallback today (yesterday & symlink excluded!)
    assert_eq!(cli_stats.models.len(), 2);
    assert_eq!(cli_stats.models[0].model, "Gemini 4 Carbon (High)");
    assert_eq!(cli_stats.models[1].model, "Claude Sonnet 4.6");

    let human = cli_stats.render_human_for_width(None);
    assert!(human.contains("Source : cli (~/.gemini/antigravity-cli) · 1 db(s)"));
    assert!(human.contains("Range  : today (2026-11-17)"));
    assert!(human.contains("Total input        :"));
    assert!(human.contains("Cache hit          :"));
    assert!(human.contains("TTFT (P10/P50/P90) : —"));
    assert!(human.contains("TPS (P10/P50/P90) : —"));
    assert!(!human.contains("evil-symlink-model"));

    // Verify `--source app` deduplicates `(antigravity/conversations/app1.db, 7)` AND excludes `antigravity-cli/*` from archive
    let app_stats = collect_token_stats_at(&home, StatsSource::App, &today_spec, &now);
    assert_eq!(app_stats.databases_scanned, 1);
    assert_eq!(app_stats.summary.request_count, 1);
    assert_eq!(app_stats.summary.uncached_input_tokens, 500);
    assert_eq!(app_stats.summary.cached_input_tokens, 500);
    assert_eq!(app_stats.summary.total_output_tokens, 40);

    // Verify `--source all` combines both and deduplicates archive vs live for both cli and app!
    let all_stats = collect_token_stats_at(&home, StatsSource::All, &today_spec, &now);
    assert_eq!(all_stats.databases_scanned, 2);
    assert_eq!(all_stats.summary.request_count, 14); // 13 cli + 1 app (zero duplicate counting!)
}

#[test]
fn synthetic_protobuf_merge_last_one_wins_model_dedup_and_wide_truncation() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    let app_dir = home.join(".gemini/antigravity");
    fs::create_dir_all(&cli_conv).unwrap();
    fs::create_dir_all(&app_dir).unwrap();

    let tz = jiff::tz::TimeZone::UTC;
    let now = "2026-11-17T18:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(tz);
    let ts = "2026-11-17T10:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;

    // 1. Corrupt trailing wire tag after valid fields MUST be rejected
    let mut corrupt_blob = make_gen_blob(10, 20, 30, 0, Some(ts), "m1", Some("Model One"));
    corrupt_blob.push(0x80); // unterminated varint
    assert!(decode_generation_event(&corrupt_blob, None).is_none());

    // 2. Concatenated `usage` (first fragment `out=0`, second fragment `out=500`) + `"Model\nOne"` vs `"Model One"`
    let db_path = cli_conv.join("merge.db");
    let conn = open_live_db(&db_path, STEPS_META_SQL);

    let timing = pb_bytes(4, &pb_varint(1, ts));
    let wrapped_concat = [
        pb_bytes(4, &[pb_varint(2, 100), pb_varint(3, 0)].concat()),
        pb_bytes(4, &pb_varint(3, 500)),
        pb_bytes(9, &timing),
        pb_bytes(21, b"Gemini\n2.5\tPro"),
    ]
    .concat();
    conn.execute(
        "INSERT INTO steps VALUES (1, 15, ?1)",
        rusqlite::params![pb_bytes(1, &pb_varint(1, ts))],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO gen_metadata VALUES (1, ?1)",
        rusqlite::params![pb_bytes(1, &wrapped_concat)],
    )
    .unwrap();

    let second_blob = make_gen_blob(
        0,
        100,
        300,
        0,
        Some(ts + 1),
        "gemini-2.5-pro",
        Some("Gemini 2.5 Pro"),
    );
    conn.execute(
        "INSERT INTO steps VALUES (2, 15, ?1)",
        rusqlite::params![pb_bytes(1, &pb_varint(1, ts + 1))],
    )
    .unwrap();
    insert_live_gen(&conn, 2, Some(&second_blob));

    // Long valid public model name (> 48 cols) exercises column width truncation (`…`)
    let long_model_name = "Gemini 4 Experimental Preview Ultra Thinking Carbon (XHigh, Extended)";
    let wide_blob = make_gen_blob(
        0,
        50,
        25,
        0,
        Some(ts + 2),
        "gemini-4-experimental-preview-ultra",
        Some(long_model_name),
    );
    conn.execute("INSERT INTO steps VALUES (3, 15, NULL)", [])
        .unwrap();
    insert_live_gen(&conn, 3, Some(&wide_blob));
    drop(conn);

    // Archive row with mismatched `total_tokens` column & unrelated `antigravity-insiders/*` row
    let arch_conn = Connection::open(app_dir.join("token_usage_archive.db")).unwrap();
    arch_conn
        .execute_batch(
            "CREATE TABLE archived_generations (
                source_key TEXT NOT NULL,
                generation_idx INTEGER NOT NULL,
                ordinal INTEGER NOT NULL,
                model TEXT,
                input_tokens TEXT,
                output_tokens TEXT,
                cached_tokens TEXT,
                total_tokens TEXT,
                timestamp_seconds INTEGER,
                valid INTEGER NOT NULL,
                oversized INTEGER NOT NULL,
                PRIMARY KEY (source_key, generation_idx)
             );",
        )
        .unwrap();
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity/conversations/old.db', 1, 0, 'Gemini\t2.5 Pro', '200', '50', '100', '999999', ?1, 1, 0)",
            rusqlite::params![ts as i64],
        )
        .unwrap();
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity-insiders/conversations/ignore.db', 1, 0, 'Gemini 4', '999', '999', '999', '2997', ?1, 1, 0)",
            rusqlite::params![ts as i64],
        )
        .unwrap();
    drop(arch_conn);

    let spec = StatsRangeSpec::SingleDate { date: now.date() };
    let stats = collect_token_stats_at(&home, StatsSource::All, &spec, &now);
    assert_eq!(stats.databases_scanned, 2); // `merge.db` + `antigravity/conversations/old.db` (`insiders` excluded!)
    assert_eq!(stats.summary.total_output_tokens, 500 + 300 + 25 + 50);
    // `"Gemini\n2.5\tPro"`, `"Gemini 2.5 Pro"`, and `"Gemini\t2.5 Pro"` MUST all merge into a single `"Gemini 2.5 Pro"` row!
    let model_one_rows: Vec<_> = stats
        .models
        .iter()
        .filter(|m| m.model == "Gemini 2.5 Pro")
        .collect();
    assert_eq!(model_one_rows.len(), 1);
    assert_eq!(model_one_rows[0].request_count, 3);
    assert_eq!(
        model_one_rows[0].total_tokens,
        model_one_rows[0].uncached_input_tokens
            + model_one_rows[0].cached_input_tokens
            + model_one_rows[0].output_tokens
    );

    let rendered = stats.render_human();
    assert!(rendered.contains("…"));
    for line in rendered.lines().skip(7) {
        assert!(
            UnicodeWidthStr::width(line) <= 120,
            "Human table line exceeded expected width: {line}"
        );
    }
}

#[test]
fn synthetic_dst_natural_day_boundaries_transition_cleanly_at_local_midnight() {
    let Ok(ny_tz) = jiff::tz::TimeZone::get("America/New_York") else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&cli_conv).unwrap();

    // 2026-11-01 is Fall-Back DST day in America/New_York (25-hour local day: 04:00:00Z ..= 2026-11-02T04:59:59Z)
    let conn = open_live_db(cli_conv.join("dst.db"), "");
    let instants = [
        ("2026-11-01T03:59:59Z", 10_u64), // 2026-10-31 23:59:59 EDT -> excluded
        ("2026-11-01T04:00:00Z", 20_u64), // 2026-11-01 00:00:00 EDT -> included
        ("2026-11-01T05:30:00Z", 30_u64), // 2026-11-01 01:30:00 EDT -> included
        ("2026-11-01T06:30:00Z", 40_u64), // 2026-11-01 01:30:00 EST -> included
        ("2026-11-02T04:59:59Z", 50_u64), // 2026-11-01 23:59:59 EST -> included
        ("2026-11-02T05:00:00Z", 60_u64), // 2026-11-02 00:00:00 EST -> excluded
    ];
    for (idx, (iso, out_tok)) in instants.iter().enumerate() {
        let secs = iso.parse::<jiff::Timestamp>().unwrap().as_second() as u64;
        let blob = make_gen_blob(0, 100, *out_tok, 0, Some(secs), "m-dst", None);
        conn.execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            rusqlite::params![(idx + 1) as i64, blob],
        )
        .unwrap();
    }
    drop(conn);

    let now = "2026-11-01T15:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(ny_tz);
    let spec = StatsRangeSpec::SingleDate {
        date: "2026-11-01".parse().unwrap(),
    };
    let stats = collect_token_stats_at(&home, StatsSource::Cli, &spec, &now);
    assert_eq!(stats.summary.request_count, 4);
    assert_eq!(stats.summary.total_output_tokens, 20 + 30 + 40 + 50);
}

#[test]
fn closed_wal_db_and_live_wal_db_produce_zero_companion_writes_or_mutations() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&cli_conv).unwrap();

    let ts = "2026-11-17T10:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;
    let now = "2026-11-17T18:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC);
    let spec = StatsRangeSpec::SingleDate { date: now.date() };

    // 1. Create a WAL-mode database and cleanly close the writer so ONLY `closed_wal.db` remains in `conversations/`
    let closed_wal_db = cli_conv.join("closed_wal.db");
    let wconn = open_live_db(&closed_wal_db, "PRAGMA journal_mode = WAL;");
    wconn
        .execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(
                10,
                90,
                25,
                0,
                Some(ts),
                "m-wal",
                Some("WAL Model")
            )],
        )
        .unwrap();
    drop(wconn);

    assert!(!cli_conv.join("closed_wal.db-wal").exists());
    assert!(!cli_conv.join("closed_wal.db-shm").exists());
    let before_bytes = fs::read(&closed_wal_db).unwrap();

    let stats = collect_token_stats_at(&home, StatsSource::Cli, &spec, &now);
    assert_eq!(stats.databases_scanned, 1);
    assert_eq!(stats.unreadable_databases, 0);
    assert_eq!(stats.summary.request_count, 1);
    assert_eq!(stats.summary.total_output_tokens, 25);

    // Zero `-wal` or `-shm` companion files created, and main `.db` bytes untouched!
    assert!(
        !cli_conv.join("closed_wal.db-wal").exists(),
        "stats must NEVER create -wal companion file on closed WAL database"
    );
    assert!(
        !cli_conv.join("closed_wal.db-shm").exists(),
        "stats must NEVER create -shm companion file on closed WAL database"
    );
    assert_eq!(fs::read(&closed_wal_db).unwrap(), before_bytes);

    // 2. Also test orphaned `-wal` WITHOUT `-shm` (simulated crashed writer): reads WAL frames with zero `-shm` creation!
    let orphan_db = cli_conv.join("orphan_wal.db");
    let oconn = open_live_db(
        &orphan_db,
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;",
    );
    oconn
        .execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(5, 45, 75, 0, Some(ts), "m-orphan", None)],
        )
        .unwrap();
    // Copy `.db` and `-wal` without `-shm` into a second clean directory to simulate post-crash state
    let crash_home = tmp.path().join("crash_home");
    let crash_conv = crash_home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&crash_conv).unwrap();
    fs::copy(&orphan_db, crash_conv.join("crashed.db")).unwrap();
    fs::copy(
        cli_conv.join("orphan_wal.db-wal"),
        crash_conv.join("crashed.db-wal"),
    )
    .unwrap();
    drop(oconn);

    assert!(!crash_conv.join("crashed.db-shm").exists());
    let crash_stats = collect_token_stats_at(&crash_home, StatsSource::Cli, &spec, &now);
    assert_eq!(crash_stats.databases_scanned, 1);
    assert_eq!(crash_stats.summary.request_count, 1);
    assert_eq!(crash_stats.summary.total_output_tokens, 75);
    assert!(
        !crash_conv.join("crashed.db-shm").exists(),
        "stats must NEVER create -shm when reading orphaned -wal"
    );
}

#[test]
fn invalid_archive_falls_back_to_live_and_null_total_tokens_still_recomputes() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let app_conv = home.join(".gemini/antigravity/conversations");
    fs::create_dir_all(&app_conv).unwrap();

    let ts = "2026-11-17T11:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;
    let now = "2026-11-17T18:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC);
    let spec = StatsRangeSpec::SingleDate { date: now.date() };

    // Live `app_live.db` has valid generation `idx = 1` (output = 120)
    let live_conn = open_live_db(app_conv.join("app_live.db"), "");
    live_conn
        .execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(
                10,
                90,
                120,
                200,
                Some(ts),
                "m-live",
                Some("Live Fallback Model")
            )],
        )
        .unwrap();
    drop(live_conn);

    // Archive has:
    // (a) INVALID row (`valid = 0`) for `('antigravity/conversations/app_live.db', 1)` -> MUST NOT shadow valid live row!
    // (b) VALID row for `('antigravity/conversations/archived_only.db', 2)` with `total_tokens = NULL` -> MUST still recompute!
    let arch_conn = open_archive_db(&home.join(".gemini/antigravity"), true);
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity/conversations/app_live.db', 1, 0, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0)",
            [],
        )
        .unwrap();
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity/conversations/archived_only.db', 2, 0, 'Archived Model', '300', '80', '100', NULL, ?1, 1, 0)",
            rusqlite::params![ts as i64],
        )
        .unwrap();
    drop(arch_conn);

    let stats = collect_token_stats_at(&home, StatsSource::App, &spec, &now);
    assert_eq!(stats.databases_scanned, 2);
    assert_eq!(stats.generations_scanned, 2); // Unique count: 1 from live + 1 from archive
    assert_eq!(stats.summary.request_count, 2);
    assert_eq!(stats.summary.total_output_tokens, 120 + 80);
    assert_eq!(stats.summary.uncached_input_tokens, 100 + 300);
    assert_eq!(stats.summary.cached_input_tokens, 200 + 100);
}

#[test]
fn model_name_filter_allows_new_models_and_redacts_secrets_and_symlink_home_errors() {
    let ts = "2026-11-17T10:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;

    // Corrupt UTF-8 in label fails the record cleanly.
    let timing = pb_bytes(4, &pb_varint(1, ts));
    let bad_utf8_label = [
        pb_bytes(4, &pb_varint(2, 50)),
        pb_bytes(9, &timing),
        pb_bytes(19, b"valid-fallback-id"),
        pb_bytes(21, &[0xff, 0xfe]),
    ]
    .concat();
    assert!(decode_generation_event(&pb_bytes(1, &bad_utf8_label), None).is_none());

    // Safe public & future upstream model names pass through without a hardcoded dictionary.
    for valid in [
        "Gemini 4 Carbon (High)",
        "Gemini 5 Quantum (Ultra)",
        "gpt-oss-120b-medium",
        "MODEL_PLACEHOLDER_M18",
        "Nova-7-Pro",
    ] {
        let blob = make_gen_blob(10, 20, 30, 0, Some(ts), valid, Some(valid));
        assert_eq!(decode_generation_event(&blob, None).unwrap().model, valid);
    }

    // Paths, emails, URLs, non-ASCII, and credential prefixes map to `"Unknown"`.
    for sensitive in [
        "alice@example.com",
        "/home/alice/.gemini/secret.db",
        "fixtures/private.db",
        "C:\\Users\\alice\\token",
        "https://example.com/oauth?code=4/abc",
        "1//0gSuperSecretRefreshTokenValue",
        "ya29.a0AfH6SMBxSecretAccessToken",
        "GOCSPX-SuperSecretClientValue",
        "go-keyring-base64:eyJ0b2tlbiI6MTIzfQ",
        "file:/tmp/secret-path.db",
        "unix:/run/user/1000/bus",
        "本地模型说明",
    ] {
        let blob = make_gen_blob(10, 20, 30, 0, Some(ts), sensitive, Some(sensitive));
        assert_eq!(
            decode_generation_event(&blob, None).unwrap().model,
            "Unknown",
            "leaked untrusted model string: {sensitive}"
        );
    }

    // Symlinked `home_dir` succeeds with identical stats; dangling `home_dir` never echoes paths.
    let tmp = tempfile::tempdir().unwrap();
    let real_home = tmp.path().join("real_secret_home_dir_name");
    let real_conv = real_home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&real_conv).unwrap();
    let db_conn = open_live_db(real_conv.join("session.db"), "");
    db_conn
        .execute(
            "INSERT INTO gen_metadata (idx, data) VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(
                10,
                20,
                30,
                0,
                Some(ts),
                "gemini-2.5-pro",
                None
            )],
        )
        .unwrap();
    drop(db_conn);

    let sym_home = tmp.path().join("sym_home_secret_name");
    std::os::unix::fs::symlink(&real_home, &sym_home).unwrap();
    let stats_args = StatsArgs {
        source: Some(CliStatsSource::Cli),
        range: Some(CliStatsRange::All),
        date: None,
        from: None,
        to: None,
        recent: None,
        watch: None,
        extra_dirs: Vec::new(),
    };
    let real_stats = collect_token_stats(
        &HeadlessPaths::with_explicit(real_home, tmp.path().join("d"), tmp.path().join("c")),
        &stats_args,
    )
    .unwrap();
    let sym_stats = collect_token_stats(
        &HeadlessPaths::with_explicit(sym_home, tmp.path().join("d"), tmp.path().join("c")),
        &stats_args,
    )
    .unwrap();
    assert_eq!(sym_stats.databases_scanned, 1);
    assert_eq!(
        serde_json::to_value(&sym_stats.summary).unwrap(),
        serde_json::to_value(&real_stats.summary).unwrap()
    );

    let dangling_home = tmp.path().join("dangling_home_secret_name");
    std::os::unix::fs::symlink(tmp.path().join("missing_secret_target"), &dangling_home).unwrap();
    let err = collect_token_stats(
        &HeadlessPaths::with_explicit(dangling_home, tmp.path().join("d"), tmp.path().join("c")),
        &stats_args,
    )
    .unwrap_err();
    assert!(!err.message.contains("dangling_home_secret_name"));
    assert!(!err.message.contains("missing_secret_target"));
}

#[test]
fn snapshot_retry_reopens_on_source_change_and_fails_immediately_on_static_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("changing.db");
    {
        let wconn = Connection::open(&db_path).unwrap();
        wconn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, val INTEGER);
                 INSERT INTO items VALUES (1, 88);",
            )
            .unwrap();
    }

    // Source mutation mid-scan triggers bounded retry and reads updated snapshot.
    let mut calls = 0usize;
    let outcome = scan_sqlite_with_retry(&db_path, |conn| {
        calls += 1;
        let sum: i64 = conn.query_row("SELECT SUM(val) FROM items", [], |r| r.get(0))?;
        if calls == 1 {
            let live_w = Connection::open(&db_path).unwrap();
            live_w
                .execute("INSERT INTO items VALUES (2, 12)", [])
                .unwrap();
        }
        Ok(sum)
    });
    assert!(matches!(outcome, Probe::Ready(100)));
    assert_eq!(calls, 2);

    // Static unchanged DB returning `SQLITE_CORRUPT` fails on attempt 0 without retry spin.
    let mut static_calls = 0usize;
    let static_res: Probe<()> = scan_sqlite_with_retry(&db_path, |_| {
        static_calls += 1;
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseCorrupt,
                extended_code: rusqlite::ffi::SQLITE_CORRUPT,
            },
            None,
        ))
    });
    assert!(matches!(static_res, Probe::Unreadable));
    assert_eq!(static_calls, 1);

    // Percent-encoding handles spaces, `#`, `?`, and `%` in closed DB paths.
    let special_db = tmp.path().join("conv #1?a%20b.db");
    {
        let c = Connection::open(&special_db).unwrap();
        c.execute_batch("CREATE TABLE t (v INTEGER); INSERT INTO t VALUES (7);")
            .unwrap();
    }
    let sp = scan_sqlite_with_retry(&special_db, |c| {
        c.query_row("SELECT v FROM t", [], |r| r.get::<_, i64>(0))
    });
    assert!(matches!(sp, Probe::Ready(7)));
}

#[test]
fn performance_quantiles_filter_retries_short_streams_and_archived_live_timings() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    let app_conv = home.join(".gemini/antigravity/conversations");
    fs::create_dir_all(&cli_conv).unwrap();
    fs::create_dir_all(&app_conv).unwrap();

    let tz = jiff::tz::TimeZone::UTC;
    let now = "2026-11-18T16:45:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(tz);
    let ts_today = "2026-11-18T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;
    let ts_old = "2026-11-01T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;

    let make_perf_blob = |out_tok: u64,
                          ttft_ms: u64,
                          stream_ms: u64,
                          retries: Option<u64>,
                          ts: u64,
                          label: &str|
     -> Vec<u8> {
        let usage = [
            pb_varint(1, 500),
            pb_varint(2, 1_500),
            pb_varint(3, out_tok),
            pb_varint(5, 8_000),
        ]
        .concat();
        let ttft_dur = [
            pb_varint(1, ttft_ms / 1000),
            pb_varint(2, (ttft_ms % 1000) * 1_000_000),
        ]
        .concat();
        let stream_dur = [
            pb_varint(1, stream_ms / 1000),
            pb_varint(2, (stream_ms % 1000) * 1_000_000),
        ]
        .concat();
        let timing = pb_bytes(4, &pb_varint(1, ts));
        let mut wrapped = [
            pb_bytes(4, &usage),
            pb_bytes(9, &timing),
            pb_bytes(11, &ttft_dur),
            pb_bytes(12, &stream_dur),
            pb_bytes(19, b"gemini-4-carbon"),
            pb_bytes(21, label.as_bytes()),
        ]
        .concat();
        if let Some(r) = retries {
            wrapped.extend(pb_varint(14, r));
        }
        pb_bytes(1, &wrapped)
    };

    let sample_ok = make_perf_blob(100, 1_000, 1_000, None, ts_today, "Gemini 4");
    let mut sample_err = sample_ok.clone();
    sample_err.extend(pb_bytes(5, b"synthetic upstream error"));
    assert_eq!(
        classify_live_step_status(Some(5), &sample_ok),
        StatsCallStatus::Cleared
    );
    assert_eq!(
        classify_live_step_status(Some(5), &sample_err),
        StatsCallStatus::Error
    );
    assert!(is_tps_eligible_status(StatsCallStatus::Ok));
    assert!(is_tps_eligible_status(StatsCallStatus::Cleared));
    assert!(!is_tps_eligible_status(StatsCallStatus::Error));
    assert!(!is_tps_eligible_status(StatsCallStatus::Canceled));
    assert!(!is_tps_eligible_status(StatsCallStatus::Interrupted));

    let cli_conn = open_live_db(cli_conv.join("perf_cli.db"), "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB, status INTEGER, step_payload BLOB);");
    let large_payload = vec![0x5Au8; 1_200_000];
    for i in 1..=9_u64 {
        // Verify large (>1 MiB) `step_payload` does not suppress valid TPS.
        let payload_opt = (i == 2).then_some(large_payload.as_slice());
        cli_conn
            .execute(
                "INSERT INTO steps VALUES (?1, 15, ?2, 3, ?3)",
                rusqlite::params![
                    i as i64,
                    pb_bytes(1, &pb_varint(1, ts_today + i)),
                    payload_opt
                ],
            )
            .unwrap();
        let (out_tok, stream_ms) = if i == 1 {
            (10, 1_000)
        } else {
            (200 * i, 20_000)
        };
        cli_conn
            .execute(
                "INSERT INTO gen_metadata VALUES (?1, ?2)",
                rusqlite::params![
                    i as i64,
                    make_perf_blob(
                        out_tok,
                        i * 1000,
                        stream_ms,
                        Some(0),
                        ts_today + i,
                        "Gemini 4 Carbon (High)"
                    )
                ],
            )
            .unwrap();
    }
    // Excluded rows: retries=2, status=7, stream<1.0s, out-of-range date
    for (idx, status, ttft_ms, stream_ms, retries, ts) in [
        (
            20_i64,
            3_i64,
            999_000_u64,
            5_000_u64,
            Some(2_u64),
            ts_today + 20,
        ),
        (21, 7, 888_000, 5_000, None, ts_today + 21),
        (23, 3, 666_000, 800, None, ts_today + 23),
        (24, 3, 555_000, 5_000, None, ts_old),
    ] {
        cli_conn
            .execute(
                "INSERT INTO steps VALUES (?1, 15, NULL, ?2, NULL)",
                rusqlite::params![idx, status],
            )
            .unwrap();
        cli_conn
            .execute(
                "INSERT INTO gen_metadata VALUES (?1, ?2)",
                rusqlite::params![
                    idx,
                    make_perf_blob(
                        500,
                        ttft_ms,
                        stream_ms,
                        retries,
                        ts,
                        "Gemini 4 Carbon (High)"
                    )
                ],
            )
            .unwrap();
    }
    drop(cli_conn);

    // Archived App row enriched with live DB timing (10th sample: TTFT=10s, TPS=100) without double-counting tokens
    let app_conn = open_live_db(app_conv.join("perf_app.db"), STEPS_STATUS_SQL);
    insert_live_step(&app_conn, 1, None, Some(3));
    app_conn
        .execute(
            "INSERT INTO gen_metadata VALUES (7, ?1)",
            rusqlite::params![make_perf_blob(
                2_000,
                10_000,
                20_000,
                None,
                ts_today + 30,
                "Gemini 4 Hydrogen (XHigh)"
            )],
        )
        .unwrap();
    drop(app_conn);
    let arch_conn = open_archive_db(&home.join(".gemini/antigravity"), true);
    arch_conn
        .execute(
            "INSERT INTO archived_generations VALUES ('antigravity/conversations/perf_app.db', 7, 0, 'Gemini 4 Hydrogen (XHigh)', '2000', '2300', '8000', '12300', ?1, 1, 0)",
            rusqlite::params![(ts_today + 30) as i64],
        )
        .unwrap();
    drop(arch_conn);

    let range_7d = StatsRangeSpec::Preset {
        preset: StatsPresetRange::Days(7),
        from: "2026-11-12".parse().unwrap(),
        to: "2026-11-18".parse().unwrap(),
    };
    let all_view = collect_token_stats_at(&home, StatsSource::All, &range_7d, &now);
    assert_eq!(all_view.databases_scanned, 2);
    assert_eq!(all_view.summary.request_count, 13);
    let perf = all_view.performance.as_ref().unwrap();
    assert_eq!(perf.sample_count, 10);
    assert_eq!(perf.model_count, 2);
    assert_eq!(perf.source_count, 2);
    assert!((perf.ttft_seconds.p10 - 1.9).abs() < 1e-9);
    assert!((perf.ttft_seconds.p50 - 5.5).abs() < 1e-9);
    assert!((perf.ttft_seconds.p90 - 9.1).abs() < 1e-9);
    assert!((perf.output_tps.p10 - 19.0).abs() < 1e-9);
    assert!((perf.output_tps.p50 - 55.0).abs() < 1e-9);
    assert!((perf.output_tps.p90 - 91.0).abs() < 1e-9);

    for cols in [120usize, 90, 80, 48] {
        let out = all_view.render_human_for_width(Some(cols));
        for line in out.lines() {
            assert!(
                UnicodeWidthStr::width(line) <= cols,
                "overflow {cols}: {line}"
            );
        }
    }
}

#[test]
fn stats_list_recent_cap_archive_budget_and_null_ordinal_pairing() {
    assert_eq!(compute_capped_hit_tenths(0, 0), None);
    assert_eq!(compute_capped_hit_tenths(10_000, 0), Some(0));
    assert_eq!(compute_capped_hit_tenths(0, 50_000), Some(1000));
    assert_eq!(compute_capped_hit_tenths(3_000, 584_100), Some(995));
    assert_eq!(compute_capped_hit_tenths(1, 1_000_000), Some(999));

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_conv = home.join(".gemini/antigravity-cli/conversations");
    let app_dir = home.join(".gemini/antigravity");
    let app_conv = app_dir.join("conversations");
    fs::create_dir_all(&cli_conv).unwrap();
    fs::create_dir_all(&app_conv).unwrap();

    let tz = jiff::tz::TimeZone::UTC;
    let now = "2026-11-19T09:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .to_zoned(tz);
    let utc_u64 = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_second() as u64;
    let (t1, t2, t3) = (
        utc_u64("2026-11-18T23:59:50Z"),
        utc_u64("2026-11-19T00:00:10Z"),
        utc_u64("2026-11-19T08:25:28Z"),
    );

    let make_timed = |out_tok: u64, ttft_s: u64, stream_s: u64, ts: u64, err: Option<&[u8]>| {
        let usage = [
            pb_varint(1, 200),
            pb_varint(2, 100),
            pb_varint(3, out_tok),
            pb_varint(5, 700),
        ]
        .concat();
        let wrapped = [
            pb_bytes(4, &usage),
            pb_bytes(9, &pb_bytes(4, &pb_varint(1, ts))),
            pb_bytes(11, &pb_varint(1, ttft_s)),
            pb_bytes(12, &pb_varint(1, stream_s)),
            pb_bytes(19, b"gemini-3.1-pro"),
            pb_bytes(21, b"Gemini 3.1 Pro (High)"),
        ]
        .concat();
        let mut outer = pb_bytes(1, &wrapped);
        if let Some(e) = err {
            outer.extend(pb_bytes(5, e));
        }
        outer
    };

    // Status split (intr, canc, err(field5), clr, ok) + NULL ordinal guard (`idx=0` has NULL data with completed step)
    let conn = open_live_db(cli_conv.join("list.db"), STEPS_STATUS_SQL);
    insert_live_step(&conn, 0, None, Some(3));
    insert_live_gen(&conn, 0, None);
    for (idx, status, out_tok, ts, err) in [
        (1_i64, 12_i64, 400_u64, t3 + 1, None),
        (2, 6, 300, t3 + 2, None),
        (3, 5, 600, t3 + 3, Some(b"err".as_slice())),
        (4, 5, 400, t3 + 4, None),
        (5, 3, 200, t3 + 5, None),
    ] {
        conn.execute(
            "INSERT INTO steps VALUES (?1, 15, NULL, ?2)",
            rusqlite::params![idx, status],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            rusqlite::params![idx, make_timed(out_tok, 2, 4, ts, err)],
        )
        .unwrap();
    }
    drop(conn);

    // Cross-midnight archive override + duplicate unindexed live idx + bad UTF-8 archive row fallback + missing `steps.idx`
    let aconn = Connection::open(app_conv.join("cross.db")).unwrap();
    aconn
        .execute_batch(
            "CREATE TABLE steps (step_type INTEGER, metadata BLOB);
             CREATE TABLE gen_metadata (idx INTEGER, data BLOB);",
        )
        .unwrap();
    for _ in 0..2 {
        aconn
            .execute(
                "INSERT INTO gen_metadata VALUES (1, ?1)",
                rusqlite::params![make_timed(100, 2, 4, t2, None)],
            )
            .unwrap();
    }
    aconn
        .execute(
            "INSERT INTO gen_metadata VALUES (2, ?1)",
            rusqlite::params![make_timed(50, 2, 4, t2 + 1, None)],
        )
        .unwrap();
    drop(aconn);

    let arch = open_archive_db(&app_dir, false);
    arch.execute(
        "INSERT INTO archived_generations VALUES ('antigravity/conversations/cross.db', 1, 0, 'Gemini 4 Carbon (High)', '100', '100', '0', '200', ?1, 1, 0)",
        rusqlite::params![t1 as i64],
    )
    .unwrap();
    arch.execute(
        "INSERT INTO archived_generations VALUES ('antigravity/conversations/cross.db', 2, 0, CAST(X'FFFE' AS TEXT), '50', '50', '0', NULL, ?1, 1, 0)",
        rusqlite::params![t2 as i64],
    )
    .unwrap();
    drop(arch);

    let list_all =
        collect_token_stats_list_at(&home, StatsSource::Cli, &StatsRangeSpec::AllTime, &now);
    assert_eq!(list_all.items.len(), 5);
    assert_eq!(list_all.items[0].status, StatsCallStatus::Ok);
    assert_eq!(list_all.items[0].output_tps, Some(50.0));
    assert_eq!(list_all.items[1].status, StatsCallStatus::Cleared);
    assert_eq!(list_all.items[1].output_tps, Some(100.0));
    assert_eq!(list_all.items[2].status, StatsCallStatus::Error);
    assert_eq!(list_all.items[2].output_tps, None);
    assert_eq!(list_all.items[3].status, StatsCallStatus::Canceled);
    assert_eq!(list_all.items[4].status, StatsCallStatus::Interrupted);

    for cols in [120usize, 95, 80, 48] {
        let rendered = list_all.render_human_for_width(Some(cols));
        for line in rendered.lines() {
            assert!(
                UnicodeWidthStr::width(line) <= cols,
                "overflow {cols}: {line}"
            );
        }
    }

    let app_day1 = collect_token_stats_at(
        &home,
        StatsSource::App,
        &StatsRangeSpec::SingleDate {
            date: "2026-11-18".parse().unwrap(),
        },
        &now,
    );
    assert_eq!(app_day1.unreadable_databases, 0);
    assert_eq!(app_day1.summary.request_count, 1);

    let app_day2 = collect_token_stats_at(
        &home,
        StatsSource::App,
        &StatsRangeSpec::SingleDate {
            date: "2026-11-19".parse().unwrap(),
        },
        &now,
    );
    assert_eq!(app_day2.summary.request_count, 1); // rescued from bad-UTF-8 archive row

    // Archive row budget enforcement degrades cleanly to `unreadable_databases += 1`
    let over_arch = collect_token_stats_at_with_budget_and_extra(
        &home,
        StatsSource::App,
        &[],
        &StatsRangeSpec::AllTime,
        &now,
        1,
    );
    assert_eq!(over_arch.unreadable_databases, 1);

    // 505 rows cap at 500 with `truncated: true`
    let cap_home = tmp.path().join("cap_home");
    let cap_conv = cap_home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&cap_conv).unwrap();
    let cap_conn = Connection::open(cap_conv.join("many.db")).unwrap();
    cap_conn
        .execute_batch("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB); BEGIN;")
        .unwrap();
    for idx in 1..=505_i64 {
        cap_conn
            .execute(
                "INSERT INTO gen_metadata VALUES (?1, ?2)",
                rusqlite::params![
                    idx,
                    make_gen_blob(
                        1,
                        9,
                        5,
                        0,
                        Some(t3 + idx as u64),
                        "m-cap",
                        Some("Cap Model")
                    )
                ],
            )
            .unwrap();
    }
    cap_conn.execute_batch("COMMIT;").unwrap();
    drop(cap_conn);
    let capped =
        collect_token_stats_list_at(&cap_home, StatsSource::Cli, &StatsRangeSpec::AllTime, &now);
    assert_eq!(capped.total_matching, 505);
    assert_eq!(capped.shown_count, 500);
    assert!(capped.truncated);
}

#[test]
fn stats_extra_dirs_validation_shapes_dedup_symlinks_source_scope_and_watch_fingerprint() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let now = jiff::Timestamp::from_second(1_763_400_000)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC);
    let ts = 1_763_390_000_u64;

    let seed_db = |conv_dir: &Path, name: &str, out_tok: u64, model: &str| {
        fs::create_dir_all(conv_dir).unwrap();
        let conn = Connection::open(conv_dir.join(name)).unwrap();
        conn.execute_batch("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);")
            .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(100, 200, out_tok, 50, Some(ts), model, None)],
        )
        .unwrap();
    };

    // Validation rejects relative, dot-segment, empty, and bare tilde entries without path echo.
    for bad in [
        "",
        "   ",
        "relative/dir",
        "./local",
        "/tmp/../etc/secret_dir_name",
        "~/../secret_dir_name",
        "~",
        "~/",
    ] {
        let err = resolve_stats_extra_dirs(&home, &[bad.to_string()], &[]).unwrap_err();
        assert_eq!(err.exit_code.as_i32(), 2);
        assert!(!err.message.contains("secret_dir_name"));
    }

    // Official CLI + App DBs plus two extra-dir shapes (direct & 1-level parent), deep-nested ignored,
    // base symlink allowed, escaping child symlink ignored.
    seed_db(
        &home.join(".gemini/antigravity-cli/conversations"),
        "cli.db",
        10,
        "gemini-4-neon",
    );
    seed_db(
        &home.join(".gemini/antigravity/conversations"),
        "app.db",
        20,
        "gemini-4-neon",
    );
    let direct_real = tmp.path().join("direct_real");
    seed_db(
        &direct_real.join("conversations"),
        "d1.db",
        30,
        "gemini-4-neon",
    );
    let direct_sym = tmp.path().join("direct_sym");
    symlink(&direct_real, &direct_sym).unwrap();

    let parent_dir = home.join(".config/host/sessions");
    seed_db(
        &parent_dir.join("sess-a/conversations"),
        "s1.db",
        40,
        "gemini-4-neon",
    );
    // 2-level nested directory MUST NOT be scanned.
    seed_db(
        &parent_dir.join("sess-a/nested/conversations"),
        "deep.db",
        999,
        "gemini-4-neon",
    );
    // Child symlink pointing outside configured root MUST NOT be followed.
    let outside = tmp.path().join("outside_escape");
    seed_db(
        &outside.join("conversations"),
        "esc.db",
        888,
        "gemini-4-neon",
    );
    symlink(&outside, parent_dir.join("escaped_link")).unwrap();

    let extra = resolve_stats_extra_dirs(
        &home,
        &[
            "~/.config/host/sessions".into(),
            direct_sym.to_string_lossy().into_owned(),
            // Duplicates official CLI dir and direct_real -> must count once only.
            "~/.gemini/antigravity-cli".into(),
            direct_real.to_string_lossy().into_owned(),
        ],
        &[],
    )
    .unwrap();

    let cli_view = collect_token_stats_at_with_extra_dirs(
        &home,
        StatsSource::Cli,
        &extra,
        &StatsRangeSpec::AllTime,
        &now,
    );
    assert_eq!(cli_view.databases_scanned, 3);
    assert_eq!(cli_view.summary.total_output_tokens, 10 + 30 + 40);

    let all_view = collect_token_stats_at_with_extra_dirs(
        &home,
        StatsSource::All,
        &extra,
        &StatsRangeSpec::AllTime,
        &now,
    );
    assert_eq!(all_view.databases_scanned, 4);
    assert_eq!(all_view.summary.total_output_tokens, 10 + 20 + 30 + 40);

    let app_view = collect_token_stats_at_with_extra_dirs(
        &home,
        StatsSource::App,
        &extra,
        &StatsRangeSpec::AllTime,
        &now,
    );
    assert_eq!(app_view.databases_scanned, 1);
    assert_eq!(app_view.summary.total_output_tokens, 20);

    // Watch fingerprint covers extra_dirs and detects new DB creation under 1-level child dir.
    let fp1 =
        watch::compute_stats_watch_fingerprint_with_extra_dirs(&home, StatsSource::Cli, &extra)
            .unwrap();
    seed_db(
        &parent_dir.join("sess-b/conversations"),
        "s2.db",
        50,
        "gemini-4-neon",
    );
    let fp2 =
        watch::compute_stats_watch_fingerprint_with_extra_dirs(&home, StatsSource::Cli, &extra)
            .unwrap();
    assert_ne!(fp1, fp2);
}

#[test]
fn stats_turn_uuid_pairing_wal_snapshot_and_provider_model_allowlist() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let conv_dir = home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&conv_dir).unwrap();
    let now = jiff::Timestamp::from_second(1_763_400_000)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC);

    let turn1 = "11111111-2222-4333-8444-555555555555";
    let turn2 = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let mk_step_meta = |ts: u64, turn_u: &str, rid: Option<&[u8]>| -> Vec<u8> {
        let mut m = pb_bytes(1, &pb_varint(1, ts));
        m.extend(pb_bytes(12, turn_u.as_bytes()));
        if let Some(r) = rid {
            m.extend(pb_bytes(35, r));
        }
        m
    };
    let mk_gen = |turn_u: &str,
                  rid: Option<&[u8]>,
                  raw_in: u64,
                  out_tok: u64,
                  model_id: &str,
                  label: Option<&str>,
                  err: Option<&str>|
     -> Vec<u8> {
        let mut usage = pb_varint(1, 100);
        if raw_in > 0 {
            usage.extend(pb_varint(2, raw_in));
        }
        if out_tok > 0 {
            usage.extend(pb_varint(3, out_tok));
        }
        if let Some(r) = rid {
            usage.extend(pb_bytes(7, r));
        }
        let mut wrapped = pb_bytes(4, &usage);
        if !model_id.is_empty() {
            wrapped.extend(pb_bytes(19, model_id.as_bytes()));
        }
        if let Some(lbl) = label {
            wrapped.extend(pb_bytes(21, lbl.as_bytes()));
        }
        let mut outer = pb_bytes(1, &wrapped);
        outer.extend(pb_bytes(4, turn_u.as_bytes()));
        if let Some(e) = err {
            outer.extend(pb_bytes(5, e.as_bytes()));
        }
        outer
    };

    // DB has 1 zero-token error attempt in turn1 (no step_type=15) followed by valid generations in turn1 and turn2.
    let db_path = conv_dir.join("active.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB);
         CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO steps VALUES (1, 15, 3, ?1)",
        rusqlite::params![mk_step_meta(1_763_390_100, turn1, Some(b"req-1"))],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO steps VALUES (2, 15, 3, ?1)",
        rusqlite::params![mk_step_meta(1_763_390_200, turn2, Some(b"req-2"))],
    )
    .unwrap();
    // gen 0: failed zero-token error attempt in turn1 (no step15 row!)
    conn.execute(
        "INSERT INTO gen_metadata VALUES (0, ?1)",
        rusqlite::params![mk_gen(
            turn1,
            None,
            0,
            0,
            "cli-proxy-api/gemini-3.8-flash-high",
            None,
            Some("upstream timeout")
        )],
    )
    .unwrap();
    // gen 1: valid generation in turn1 with provider/model id
    conn.execute(
        "INSERT INTO gen_metadata VALUES (1, ?1)",
        rusqlite::params![mk_gen(
            turn1,
            Some(b"req-1"),
            500,
            40,
            "cli-proxy-api/gemini-3.8-flash-high",
            None,
            None
        )],
    )
    .unwrap();
    // gen 2 (tail!): valid generation in turn2 with middle-dot label
    conn.execute(
        "INSERT INTO gen_metadata VALUES (2, ?1)",
        rusqlite::params![mk_gen(
            turn2,
            Some(b"req-2"),
            600,
            55,
            "cli-proxy-api/deepseek-v4.1-flash-1017",
            Some("Proxy · DeepSeek V4.1"),
            None
        )],
    )
    .unwrap();

    // Verify WAL copy-then-verify succeeds even when the live source DB is written during scan_fn!
    let live_probe = scan_sqlite_with_retry(&db_path, |ro_conn| {
        conn.execute("INSERT INTO steps VALUES (99, 14, 3, NULL)", [])?;
        let cnt: i64 = ro_conn.query_row("SELECT count(*) FROM gen_metadata", [], |r| r.get(0))?;
        Ok(cnt)
    });
    assert!(matches!(live_probe, Probe::Ready(3)));
    drop(conn);

    let list = collect_token_stats_list_at(&home, StatsSource::Cli, &StatsRangeSpec::AllTime, &now);
    assert_eq!(list.items.len(), 2, "tail generation must not be dropped");
    assert_eq!(list.items[0].timestamp, 1_763_390_200);
    assert_eq!(list.items[0].model, "Proxy · DeepSeek V4.1");
    assert_eq!(list.items[0].output_tokens, 55);
    assert_eq!(list.items[1].timestamp, 1_763_390_100);
    assert_eq!(list.items[1].model, "cli-proxy-api/gemini-3.8-flash-high");
    assert_eq!(list.items[1].output_tokens, 40);

    // Unsafe path/extension/multi-slash model strings still collapse to Unknown.
    for bad in [
        "fixtures/private.db",
        "dir/secret.json",
        "a/b/c",
        "../escape/model",
        "https://example.com/m",
    ] {
        assert_eq!(classify_model_name(bad), ModelNameClass::RejectedUntrusted);
    }
    assert_eq!(
        classify_model_name("cli-proxy-api/gemini-3.8-flash-high"),
        ModelNameClass::Valid("cli-proxy-api/gemini-3.8-flash-high".into())
    );
    assert_eq!(
        classify_model_name("Provider · Gemini 4 Neon (High)"),
        ModelNameClass::Valid("Provider · Gemini 4 Neon (High)".into())
    );
}

#[test]
fn stats_narrow_60_col_layout_and_unreadable_notice_fit_bounds() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let conv_dir = home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&conv_dir).unwrap();
    let ts = 1_763_390_000_u64;
    let now = jiff::Timestamp::from_second(1_763_400_000)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC);
    let conn = Connection::open(conv_dir.join("ok.db")).unwrap();
    conn.execute_batch("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);")
        .unwrap();
    conn.execute(
        "INSERT INTO gen_metadata VALUES (1, ?1)",
        rusqlite::params![make_gen_blob(
            1_000,
            24_000,
            2_500,
            100_000,
            Some(ts),
            "gemini-4-neon",
            Some("Gemini 4 Neon (XHigh)")
        )],
    )
    .unwrap();
    drop(conn);
    fs::write(conv_dir.join("corrupt.db"), b"not-sqlite").unwrap();

    let summary = collect_token_stats_at(&home, StatsSource::Cli, &StatsRangeSpec::AllTime, &now);
    assert_eq!(summary.unreadable_databases, 1);
    let sum_60 = summary.render_human_for_width(Some(60));
    assert!(sum_60.lines().all(|l| UnicodeWidthStr::width(l) <= 60));
    assert!(sum_60.contains("Note   : 1 database(s) skipped"));
    assert!(sum_60.contains("Reqs") && sum_60.contains("Hit%") && sum_60.contains("Total"));
    assert!(!sum_60.contains("Cached   Hit%"));
    let sum_80 = summary.render_human_for_width(Some(80));
    assert!(sum_80.contains("Cached") && sum_80.contains("Output"));

    let list = collect_token_stats_list_at(&home, StatsSource::Cli, &StatsRangeSpec::AllTime, &now);
    assert_eq!(list.unreadable_databases, 1);
    let list_60 = list.render_human_for_width(Some(60));
    assert!(list_60.lines().all(|l| UnicodeWidthStr::width(l) <= 60));
    assert!(list_60.contains("Note   : 1 database(s) skipped"));
    assert!(list_60.contains("Time") && list_60.contains("Dur") && list_60.contains("St"));
    assert!(!list_60.contains("TTFT") && list_60.contains("TPS"));
    let list_full = list.render_human_for_width(None);
    assert!(list_full.contains("TTFT") && list_full.contains("TPS"));
}

#[test]
fn pair_steps_by_unique_request_id_across_reordered_turn_and_missing_gen_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&dir).unwrap();
    let (ts0, tz) = (1_763_390_000_i64, jiff::tz::TimeZone::UTC);
    let ts = jiff::Timestamp::from_second(ts0 + 999).unwrap();
    let now = ts.to_zoned(tz);
    let conn = Connection::open(dir.join("reordered.db")).unwrap();
    let ddl = "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB); CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);";
    conn.execute_batch(ddl).unwrap();
    let ins_s = "INSERT INTO steps VALUES (?1, 15, ?2, ?3)";
    let ins_g = "INSERT INTO gen_metadata VALUES (?1, ?2)";
    let t1 = "00000000-0000-4000-8000-000000000001";
    let t2 = "00000000-0000-4000-8000-000000000002";
    for (i, st, dt, stu, srid, gtu, grid, out) in [
        (1i64, 3i64, 100u64, t1, b"ra", Some(t1), b"rb", 53u64),
        (2, 6, 200, t1, b"rb", Some(t1), b"ra", 42),
        (3, 3, 300, t2, b"rc", None, b"rc", 65),
    ] {
        let mut m = pb_bytes(1, &pb_varint(1, ts0 as u64 + dt));
        m.extend(pb_bytes(12, stu.as_bytes()));
        m.extend(pb_bytes(35, srid));
        conn.execute(ins_s, rusqlite::params![i, st, m]).unwrap();
        let u = [pb_varint(1, 100), pb_varint(3, out), pb_bytes(7, grid)].concat();
        let w = [pb_bytes(4, &u), pb_bytes(19, b"gemini-4-neon")].concat();
        let mut g = pb_bytes(1, &w);
        if let Some(t) = gtu {
            g.extend(pb_bytes(4, t.as_bytes()));
        }
        conn.execute(ins_g, rusqlite::params![i, g]).unwrap();
    }
    drop(conn);
    let all = StatsRangeSpec::AllTime;
    let r = collect_token_stats_list_at(tmp.path(), StatsSource::Cli, &all, &now);
    let f = |x: &StatsCallRecordDto| (x.timestamp - ts0, x.output_tokens, x.status);
    let got: Vec<_> = r.items.iter().map(f).collect();
    use StatsCallStatus::{Canceled, Ok};
    assert_eq!(got, [(300, 65, Ok), (200, 53, Canceled), (100, 42, Ok)]);
}
