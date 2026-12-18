mod common;

use common::IsolatedEnv;
#[cfg(feature = "stats")]
use std::fs;
#[cfg(feature = "stats")]
use std::os::unix::fs::PermissionsExt;

#[test]
fn synthetic_stats_cli_contract_covering_sources_dates_json_and_readonly() {
    let env = IsolatedEnv::new();

    for bad_args in [
        vec!["stats"],
        vec![
            "stats",
            "summary",
            "--range",
            "today",
            "--date",
            "2026-11-17",
        ],
        vec!["stats", "summary", "--range", "7d", "--from", "2026-11-01"],
        vec![
            "stats",
            "summary",
            "--date",
            "2026-11-17",
            "--from",
            "2026-11-01",
        ],
        vec!["stats", "summary", "--range", "today", "--recent", "10"],
        vec!["stats", "list", "--date", "2026-11-17", "--recent", "10"],
        vec!["stats", "summary", "--to", "2026-11-17"],
        vec!["stats", "summary", "--range", "0d"],
        vec!["stats", "summary", "--range", "03d"],
        vec!["stats", "summary", "--range", "36501d"],
        vec!["stats", "list", "--recent", "0"],
        vec!["stats", "list", "--recent", "501"],
    ] {
        let out = env.cli_cmd().args(&bad_args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "Expected exit code 2 for {bad_args:?}"
        );
    }

    #[cfg(not(feature = "stats"))]
    {
        for sub in ["summary", "list"] {
            let out = env
                .cli_cmd()
                .args(["--json", "stats", sub])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2));
            let err_json: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(err_json["ok"], false);
            assert_eq!(err_json["exit_code"], 2);
            assert!(!env.data_dir.exists(), "`stats` must never create data_dir");
        }
    }

    #[cfg(feature = "stats")]
    {
        use common::stats_fixture::{open_live_conv_db, pb_b, pb_v};

        // Empty fresh sandbox (`~/.gemini` absent): pure read-only, exit 0, zero files created
        let empty_out = env
            .cli_cmd()
            .args(["--json", "stats", "summary"])
            .output()
            .unwrap();
        assert_eq!(empty_out.status.code(), Some(0));
        assert!(!env.data_dir.exists() && !env.home.join(".gemini").exists());
        let empty_json: serde_json::Value = serde_json::from_slice(&empty_out.stdout).unwrap();
        assert_eq!(empty_json["schema_version"], 1);
        assert_eq!(empty_json["ok"], true);
        assert_eq!(empty_json["source"], "all");
        assert_eq!(empty_json["databases_scanned"], 0);
        assert_eq!(empty_json["summary"]["request_count"], 0);
        assert!(empty_json["summary"]["cache_hit_ratio"].is_null());
        assert!(empty_json["performance"].is_null());

        let empty_all_out = env
            .cli_cmd()
            .args(["--json", "stats", "summary", "--range", "all"])
            .output()
            .unwrap();
        assert_eq!(empty_all_out.status.code(), Some(0));
        let empty_all_json: serde_json::Value =
            serde_json::from_slice(&empty_all_out.stdout).unwrap();
        assert_eq!(empty_all_json["range"]["kind"], "preset");
        assert_eq!(empty_all_json["range"]["preset"], "all");
        assert!(empty_all_json["range"]["from"].is_null());
        assert!(empty_all_json["range"]["to"].is_null());

        let cli_conv = env.home.join(".gemini/antigravity-cli/conversations");
        let app_conv = env.home.join(".gemini/antigravity/conversations");
        fs::create_dir_all(&cli_conv).unwrap();
        fs::create_dir_all(&app_conv).unwrap();

        let ts_nov15 = "2026-11-15T10:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second() as u64;
        let ts_nov10 = "2026-11-10T08:30:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second() as u64;

        let make_blob = |sys_in: u64,
                         usr_in: u64,
                         out_t: u64,
                         cache_t: u64,
                         ts: u64,
                         model_id: &str,
                         label: &str|
         -> Vec<u8> {
            let usage = [
                pb_v(1, sys_in),
                pb_v(2, usr_in),
                pb_v(3, out_t),
                pb_v(5, cache_t),
            ]
            .concat();
            let timing = pb_b(4, &pb_v(1, ts));
            let ttft_dur = [pb_v(1, 2), pb_v(2, 500_000_000)].concat(); // 2.5s
            let stream_dur = pb_v(1, 10); // 10.0s
            let wrapped = [
                pb_b(4, &usage),
                pb_b(9, &timing),
                pb_b(11, &ttft_dur),
                pb_b(12, &stream_dur),
                pb_b(19, model_id.as_bytes()),
                pb_b(21, label.as_bytes()),
            ]
            .concat();
            pb_b(1, &wrapped)
        };

        let conn = open_live_conv_db(&cli_conv.join("session_a.db"));
        conn.execute(
            "INSERT INTO steps VALUES (1, 15, ?1, 3, NULL)",
            rusqlite::params![pb_b(1, &pb_v(1, ts_nov15))],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_blob(
                1_000,
                9_000,
                500,
                40_000,
                ts_nov15,
                "gemini-4-carbon",
                "Gemini 4 Carbon (High)"
            )],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps VALUES (2, 15, ?1, 3, NULL)",
            rusqlite::params![pb_b(1, &pb_v(1, ts_nov10))],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (2, ?1)",
            rusqlite::params![make_blob(
                500,
                1_500,
                200,
                8_000,
                ts_nov10,
                "gemini-4-hydrogen-xhigh",
                "Gemini 4 Hydrogen (XHigh)"
            )],
        )
        .unwrap();
        drop(conn);

        let aconn = open_live_conv_db(&app_conv.join("app_session.db"));
        aconn
            .execute(
                "INSERT INTO steps VALUES (1, 15, ?1, 3, NULL)",
                rusqlite::params![pb_b(1, &pb_v(1, ts_nov15 + 60))],
            )
            .unwrap();
        aconn
            .execute(
                "INSERT INTO gen_metadata VALUES (1, ?1)",
                rusqlite::params![make_blob(
                    2_000,
                    3_000,
                    600,
                    15_000,
                    ts_nov15 + 60,
                    "claude-opus-4-6",
                    "Claude Opus 4.6"
                )],
            )
            .unwrap();
        drop(aconn);

        // Default `stats summary --date` scans both CLI + App
        let default_d_out = env
            .cli_cmd()
            .env("TZ", "UTC0")
            .args(["stats", "summary", "--date", "2026-11-15"])
            .output()
            .unwrap();
        assert_eq!(default_d_out.status.code(), Some(0));
        let default_d_txt = String::from_utf8_lossy(&default_d_out.stdout);
        assert!(default_d_txt.contains(
            "Source : all (~/.gemini/antigravity-cli + ~/.gemini/antigravity) · 2 db(s) · latest 2026-11-15 10:01"
        ));
        assert!(default_d_txt.contains("Gemini 4 Carbon (High)"));
        assert!(default_d_txt.contains("Claude Opus 4.6"));

        // Explicit `--source cli --date`
        let d_out = env
            .cli_cmd()
            .env("TZ", "UTC0")
            .args([
                "stats",
                "summary",
                "--source",
                "cli",
                "--date",
                "2026-11-15",
            ])
            .output()
            .unwrap();
        assert_eq!(d_out.status.code(), Some(0));
        let d_txt = String::from_utf8_lossy(&d_out.stdout);
        assert!(d_txt.contains("Total input        : 50.0K (50,000)"));
        assert!(d_txt.contains("Cache hit          : 80.0%"));
        assert!(d_txt.contains("TTFT (P10/P50/P90) : 2.5 / 2.5 / 2.5 s"));
        assert!(d_txt.contains("TPS (P10/P50/P90) : 50.0 / 50.0 / 50.0 t/s"));
        assert!(!d_txt.contains("Gemini 4 Hydrogen"));

        // `--source all --from .. --to .. --json`
        let all_out = env
            .cli_cmd()
            .env("TZ", "UTC0")
            .args([
                "--json",
                "stats",
                "summary",
                "--source",
                "all",
                "--from",
                "2026-11-10",
                "--to",
                "2026-11-15",
            ])
            .output()
            .unwrap();
        assert_eq!(all_out.status.code(), Some(0));
        let all_json: serde_json::Value = serde_json::from_slice(&all_out.stdout).unwrap();
        assert_eq!(all_json["databases_scanned"], 2);
        assert_eq!(all_json["summary"]["request_count"], 3);
        assert_eq!(all_json["summary"]["total_input_tokens"], 80_000);
        assert_eq!(all_json["summary"]["total_output_tokens"], 1_300);
        assert_eq!(all_json["performance"]["sample_count"], 3);
        assert_eq!(all_json["performance"]["output_tps"]["p50"], 50.0);

        // Inverted `--from > --to`, `<N>d` preset, and `--range all` observed span
        assert_eq!(
            env.cli_cmd()
                .args([
                    "--json",
                    "stats",
                    "summary",
                    "--from",
                    "2026-11-16",
                    "--to",
                    "2026-11-15",
                ])
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
        let r_all_out = env
            .cli_cmd()
            .env("TZ", "UTC0")
            .args(["--json", "stats", "summary", "--range", "all"])
            .output()
            .unwrap();
        assert_eq!(r_all_out.status.code(), Some(0));
        let r_all_j: serde_json::Value = serde_json::from_slice(&r_all_out.stdout).unwrap();
        assert_eq!(r_all_j["range"]["from"], "2026-11-10");
        assert_eq!(r_all_j["range"]["to"], "2026-11-15");
        assert!(!env.data_dir.exists());

        // Representative multi-DB batch + open uncheckpointed WAL writer + corrupt & unreadable DBs
        let scale_env = IsolatedEnv::new();
        let scale_conv = scale_env.home.join(".gemini/antigravity-cli/conversations");
        fs::create_dir_all(&scale_conv).unwrap();
        for i in 0..19_u64 {
            let c = open_live_conv_db(&scale_conv.join(format!("conv_{i:02}.db")));
            c.execute(
                "INSERT INTO gen_metadata VALUES (1, ?1)",
                rusqlite::params![make_blob(
                    10,
                    90,
                    20,
                    0,
                    ts_nov15,
                    "gemini-4-carbon",
                    "Gemini 4 Carbon (High)"
                )],
            )
            .unwrap();
        }
        let active_wal_conn =
            rusqlite::Connection::open(scale_conv.join("conv_19_wal.db")).unwrap();
        active_wal_conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);",
            )
            .unwrap();
        active_wal_conn
            .execute(
                "INSERT INTO gen_metadata VALUES (1, ?1)",
                rusqlite::params![make_blob(
                    10,
                    90,
                    20,
                    0,
                    ts_nov15,
                    "gemini-4-carbon",
                    "Gemini 4 Carbon (High)"
                )],
            )
            .unwrap();
        fs::write(scale_conv.join("corrupt_header.db"), b"not-sqlite").unwrap();
        let is_non_root = unsafe { libc::geteuid() } != 0;
        let expected_unreadable = if is_non_root {
            let locked_db = scale_conv.join("no_perm.db");
            fs::write(&locked_db, b"").unwrap();
            fs::set_permissions(&locked_db, fs::Permissions::from_mode(0o000)).unwrap();
            2_u64
        } else {
            1_u64
        };

        let scale_out = scale_env
            .cli_cmd()
            .env("TZ", "UTC0")
            .args(["--json", "stats", "summary", "--date", "2026-11-15"])
            .output()
            .unwrap();
        if is_non_root {
            let _ = fs::set_permissions(
                scale_conv.join("no_perm.db"),
                fs::Permissions::from_mode(0o600),
            );
        }
        drop(active_wal_conn);

        assert_eq!(scale_out.status.code(), Some(0));
        let scale_json: serde_json::Value = serde_json::from_slice(&scale_out.stdout).unwrap();
        assert_eq!(scale_json["databases_scanned"], 20);
        assert_eq!(scale_json["unreadable_databases"], expected_unreadable);
        assert_eq!(scale_json["summary"]["request_count"], 20);
    }
}

#[test]
fn stats_watch_cli_validation_and_live_pty_lifecycle() {
    let env = IsolatedEnv::new();

    for bad in ["0", "3601", "notanumber"] {
        let out = env
            .cli_cmd()
            .args(["stats", "summary", "--watch", bad])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
    }
    assert_eq!(
        env.cli_cmd()
            .args(["--json", "stats", "summary", "--watch"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        env.cli_cmd()
            .args(["stats", "list", "--watch", "3"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );

    #[cfg(feature = "stats")]
    {
        use common::stats_fixture::{make_gen_blob, open_live_conv_db, pb_b, pb_v};
        use common::PtyChild;
        use std::os::fd::AsRawFd;
        use std::time::Duration;

        let env = IsolatedEnv::new();
        let cli_conv = env.home.join(".gemini/antigravity-cli/conversations");
        fs::create_dir_all(&cli_conv).unwrap();

        let mut cmd = env.cli_cmd();
        cmd.args(["stats", "summary", "--watch", "1"]);
        let mut pty = PtyChild::spawn(cmd, 100, 24, true);

        let mut screen = Vec::new();
        let initial_txt = pty.wait_for_text(&mut screen, "Live [summary]: every 1s", 100);
        assert!(
            initial_txt.contains("Live [summary]: every 1s") && initial_txt.contains("Summary"),
            "initial screen missing summary live bar:\n{initial_txt}"
        );

        // Write a live synthetic SQLite DB while `--watch 1` is open -> auto-refreshes
        let now_ts = jiff::Timestamp::now().as_second() as u64;
        let conn = open_live_conv_db(&cli_conv.join("live_watch.db"));
        conn.execute(
            "INSERT INTO steps VALUES (1, 15, ?1, 3, NULL)",
            rusqlite::params![pb_b(1, &pb_v(1, now_ts))],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (1, ?1)",
            rusqlite::params![make_gen_blob(common::stats_fixture::GenBlobSpec {
                in_t: 2_000,
                cache_t: 8_000,
                out_t: 400,
                ts: now_ts,
                ttft_s: 1,
                stream_s: 2,
                model_id: b"gemini-4-carbon",
                display_name: b"Gemini 4 Carbon",
            })],
        )
        .unwrap();
        drop(conn);

        screen.clear();
        let updated = pty.wait_for_text(&mut screen, "Gemini 4 Carbon", 150);
        assert!(
            updated.contains("Gemini 4 Carbon"),
            "watch mode did not detect live SQLite write:\n{updated}"
        );

        // Tab toggles to List view
        screen.clear();
        pty.send(b"\t");
        let list_txt = pty.wait_for_text(&mut screen, "Live [list]: every 1s", 100);
        assert!(
            list_txt.contains("Live [list]: every 1s")
                && list_txt.contains("Requests (newest first"),
            "Tab did not toggle to list view:\n{list_txt}"
        );

        // Arrow CSI sequence does not quit, and arrow + Tab returns to Summary view
        screen.clear();
        pty.send(b"\x1b[A\t");
        let back_txt = pty.wait_for_text(&mut screen, "Live [summary]: every 1s", 100);
        assert!(
            back_txt.contains("Live [summary]: every 1s") && back_txt.contains("Summary"),
            "Arrow + Tab did not return to summary view:\n{back_txt}"
        );

        // Shrink to 60x15 -> shows 60x16 too-small prompt and blocks Tab view toggle;
        // resize to 60x16 -> renders reduced Summary with compact Live bar still on summary view,
        // then Tab switches to reduced 8-col List view (with TPS), and 59x16 triggers too-small prompt.
        screen.clear();
        pty.resize(60, 15);
        let small_watch = pty.wait_for_text(&mut screen, "Too small 60x15", 80);
        assert!(small_watch.contains("need 60x16"));
        pty.send(b"\t");
        screen.clear();
        pty.resize(60, 16);
        let min_watch = pty.wait_for_text(&mut screen, "Live [summary] 1s", 80);
        assert!(
            min_watch.contains("Live [summary] 1s")
                && min_watch.contains("Total input")
                && min_watch.contains("TTFT")
                && min_watch.contains("Hit%")
                && min_watch.contains("Gemini 4 Carbon")
                && !min_watch.contains("Cached   Hit%"),
            "60x16 watch view did not show 5-col model table header and row:\n{min_watch}"
        );
        screen.clear();
        pty.send(b"\t");
        let narrow_list = pty.wait_for_text(&mut screen, "Live [list] 1s", 80);
        assert!(
            narrow_list.contains("Live [list] 1s")
                && narrow_list.contains("Dur")
                && narrow_list.contains("TPS")
                && !narrow_list.contains("TTFT"),
            "60x16 list view did not use reduced 8-col layout with TPS:\n{narrow_list}"
        );
        screen.clear();
        pty.resize(60, 20);
        pty.wait_for_text(&mut screen, "Live [list] 1s", 80);
        screen.clear();
        pty.send(b"\t");
        let narrow_sum = pty.wait_for_text(&mut screen, "Hit%", 80);
        assert!(
            narrow_sum.contains("Live [summary] 1s")
                && narrow_sum.contains("Models (sorted by total tokens)")
                && narrow_sum.contains("Hit%")
                && narrow_sum.contains("Gemini 4 Carbon")
                && !narrow_sum.contains("Cached   Hit%"),
            "60x20 summary view did not preserve full 5-col layout:\n{narrow_sum}"
        );
        screen.clear();
        pty.resize(59, 16);
        let narrow_small = pty.wait_for_text(&mut screen, "Too small 59x16", 80);
        assert!(narrow_small.contains("need 60x16"));

        // Press `q` -> clean exit 0, alt screen exited, and ECHO/ICANON restored
        screen.clear();
        pty.send(b"q");
        let mut status_opt = None;
        for _ in 0..80 {
            pty.drain(&mut screen);
            if let Some(st) = pty.child.try_wait().unwrap() {
                status_opt = Some(st);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        pty.drain(&mut screen);
        assert_eq!(
            status_opt
                .expect("stats --watch did not exit after q")
                .code(),
            Some(0)
        );
        assert!(String::from_utf8_lossy(&screen).contains("\x1b[?1049l"));
        let mut final_tio: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(pty.inspect_slave.as_raw_fd(), &mut final_tio) },
            0
        );
        assert_ne!(final_tio.c_lflag & libc::ECHO, 0);
        assert_ne!(final_tio.c_lflag & libc::ICANON, 0);
    }
}

#[cfg(feature = "stats")]
#[test]
fn stats_cleared_canceled_interrupted_cli_contract() {
    use common::stats_fixture::{open_live_conv_db, pb_b, pb_v};

    let env = IsolatedEnv::new();
    let cli_conv = env.home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&cli_conv).unwrap();

    let make_blob =
        |out_tok: u64, ttft_s: u64, stream_s: u64, ts: u64, err: Option<&[u8]>| -> Vec<u8> {
            let usage = [pb_v(1, 300), pb_v(2, 200), pb_v(3, out_tok), pb_v(5, 1_500)].concat();
            let timing = pb_b(4, &pb_v(1, ts));
            let wrapped = [
                pb_b(4, &usage),
                pb_b(9, &timing),
                pb_b(11, &pb_v(1, ttft_s)),
                pb_b(12, &pb_v(1, stream_s)),
                pb_b(19, b"gemini-3.1-pro"),
                pb_b(21, b"Gemini 3.1 Pro (High)"),
            ]
            .concat();
            let mut outer = pb_b(1, &wrapped);
            if let Some(e) = err {
                outer.extend(pb_b(5, e));
            }
            outer
        };

    let t0 = "2026-11-21T09:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as u64;
    let conn = open_live_conv_db(&cli_conv.join("status_split.db"));
    for (idx, status, out_tok, err) in [
        (1i64, 12i64, 400u64, None),
        (2, 6, 400, None),
        (3, 5, 400, Some(&b"upstream_failed"[..])),
        (4, 5, 480, None),
        (5, 3, 240, None),
    ] {
        conn.execute(
            "INSERT INTO steps VALUES (?1, 15, NULL, ?2, NULL)",
            rusqlite::params![idx, status],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            rusqlite::params![idx, make_blob(out_tok, 2, 4, t0 + (idx as u64) * 10, err)],
        )
        .unwrap();
    }
    drop(conn);

    let list_json = env
        .cli_cmd()
        .args(["--json", "stats", "list", "--range", "all"])
        .output()
        .unwrap();
    assert_eq!(list_json.status.code(), Some(0));
    let lj: serde_json::Value = serde_json::from_slice(&list_json.stdout).unwrap();
    let items = lj["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["status"], "ok");
    assert_eq!(items[0]["output_tps"].as_f64().unwrap().round() as u64, 60);
    assert_eq!(items[1]["status"], "cleared");
    assert_eq!(items[1]["output_tps"].as_f64().unwrap().round() as u64, 120);
    assert_eq!(items[2]["status"], "error");
    assert!(items[2]["output_tps"].is_null());
    assert_eq!(items[3]["status"], "canceled");
    assert!(items[3]["output_tps"].is_null());
    assert_eq!(items[4]["status"], "interrupted");
    assert!(items[4]["output_tps"].is_null());

    let sum_json = env
        .cli_cmd()
        .args(["--json", "stats", "summary", "--range", "all"])
        .output()
        .unwrap();
    assert_eq!(sum_json.status.code(), Some(0));
    let sj: serde_json::Value = serde_json::from_slice(&sum_json.stdout).unwrap();
    assert_eq!(sj["performance"]["sample_count"], 2);
    assert_eq!(
        sj["performance"]["output_tps"]["p50"]
            .as_f64()
            .unwrap()
            .round() as u64,
        90
    );

    let list_text = env
        .cli_cmd()
        .args(["stats", "list", "--range", "all"])
        .output()
        .unwrap();
    assert_eq!(list_text.status.code(), Some(0));
    let txt = String::from_utf8_lossy(&list_text.stdout);
    for tok in [" ok", " clr", " err", " canc", " intr", " 120 ", " 60 "] {
        assert!(txt.contains(tok), "missing `{tok}` in stats list:\n{txt}");
    }
}

#[cfg(feature = "stats")]
#[test]
fn stats_cli_extra_dirs_config_flag_and_unreadable_notice() {
    use common::stats_fixture::{make_gen_blob, open_live_conv_db, GenBlobSpec};

    let env = IsolatedEnv::new();
    let ts = 1_763_390_000_u64;
    let seed = |conv_dir: &std::path::Path, name: &str, out_tok: u64| {
        fs::create_dir_all(conv_dir).unwrap();
        let conn = open_live_conv_db(&conv_dir.join(name));
        let blob = make_gen_blob(GenBlobSpec {
            in_t: 300,
            cache_t: 50,
            out_t: out_tok,
            ts,
            ttft_s: 2,
            stream_s: 3,
            model_id: b"cli-proxy-api/gemini-3.8-flash-high",
            display_name: b"",
        });
        conn.execute(
            "INSERT INTO gen_metadata (idx, data) VALUES (1, ?1)",
            rusqlite::params![blob],
        )
        .unwrap();
    };

    seed(
        &env.home.join(".gemini/antigravity-cli/conversations"),
        "official.db",
        10,
    );
    let host_sessions = env.home.join(".config/host-sessions");
    seed(&host_sessions.join("s1/conversations"), "extra1.db", 25);
    let direct_extra = env._tmp.path().join("direct_extra_secret_dir");
    seed(&direct_extra.join("conversations"), "extra2.db", 40);
    fs::write(direct_extra.join("conversations/corrupt.db"), b"broken").unwrap();

    fs::create_dir_all(&env.data_dir).unwrap();
    fs::write(
        env.data_dir.join("config.json"),
        serde_json::json!({
            "schema_version": 1,
            "stats": { "extra_dirs": ["~/.config/host-sessions"] }
        })
        .to_string(),
    )
    .unwrap();

    let out = env
        .cli_cmd()
        .args([
            "--json",
            "stats",
            "summary",
            "--range",
            "all",
            "--extra-dir",
            direct_extra.to_str().unwrap(),
            "--extra-dir",
            "~/.gemini/antigravity-cli",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let raw_out = String::from_utf8_lossy(&out.stdout);
    assert!(!raw_out.contains("direct_extra_secret_dir"));
    let j: serde_json::Value = serde_json::from_str(&raw_out).unwrap();
    assert_eq!(j["schema_version"], 1);
    assert_eq!(j["databases_scanned"], 3);
    assert_eq!(j["unreadable_databases"], 1);
    assert_eq!(j["summary"]["total_output_tokens"], 75);
    assert_eq!(
        j["models"][0]["model"],
        "cli-proxy-api/gemini-3.8-flash-high"
    );

    // `--source app` excludes extra dirs.
    let app_out = env
        .cli_cmd()
        .args([
            "--json",
            "stats",
            "summary",
            "--source",
            "app",
            "--range",
            "all",
            "--extra-dir",
            direct_extra.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(app_out.status.code(), Some(0));
    let app_j: serde_json::Value = serde_json::from_slice(&app_out.stdout).unwrap();
    assert_eq!(app_j["databases_scanned"], 0);

    // Human output surfaces sanitized unreadable notice without echoing extra directory paths.
    let human = env
        .cli_cmd()
        .args([
            "stats",
            "summary",
            "--range",
            "all",
            "--extra-dir",
            direct_extra.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(0));
    let htxt = String::from_utf8_lossy(&human.stdout);
    assert!(htxt.contains("Note   : 1 database(s) skipped"));
    assert!(!htxt.contains("direct_extra_secret_dir"));

    // Invalid relative `--extra-dir` fails with exit code 2 and zero path echo.
    let bad = env
        .cli_cmd()
        .args(["stats", "summary", "--extra-dir", "relative/secret_rel_dir"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("secret_rel_dir"));
}

#[cfg(feature = "stats")]
#[test]
fn stats_fails_closed_when_config_file_unreadable() {
    let env = IsolatedEnv::new();
    let extra = env._tmp.path().join("extra_cfg_secret");
    fs::create_dir_all(extra.join("conversations")).unwrap();
    let conn = common::stats_fixture::open_live_conv_db(&extra.join("conversations/s.db"));
    drop(conn);
    let data = env._tmp.path().join("secret_cfg_store_dir");
    let run = |a: &[&str]| env.cli_cmd_with_data_dir(&data).args(a).output().unwrap();
    let dbs = |o: &std::process::Output| {
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["databases_scanned"]
            .as_u64()
    };

    let no_cfg = run(&["--json", "stats", "summary", "--range", "all"]);
    assert_eq!((no_cfg.status.code(), dbs(&no_cfg)), (Some(0), Some(0)));

    fs::create_dir_all(&data).unwrap();
    let cfg = data.join("config.json");
    let body = format!(
        r#"{{"schema_version":1,"stats":{{"extra_dirs":[{:?}]}}}}"#,
        extra.to_str().unwrap()
    );
    fs::write(&cfg, body).unwrap();
    let ok_cfg = run(&["--json", "stats", "summary", "--range", "all"]);
    assert_eq!((ok_cfg.status.code(), dbs(&ok_cfg)), (Some(0), Some(1)));

    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&cfg).is_err() {
        let locked = run(&["stats", "summary", "--range", "all"]);
        let err = String::from_utf8_lossy(&locked.stderr);
        assert_eq!(locked.status.code(), Some(1));
        assert!(err.contains("Cannot read `config.json`") && !err.contains("secret_cfg_store_dir"));
    }
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
}
