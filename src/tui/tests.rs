use super::*;
use crate::domain::account::{AccountRecord, RuntimeState, SessionIdentity};
use crate::domain::quota::{QuotaBucket, QuotaGroup, QuotaObservation, QuotaSourceEnv};
use crate::domain::token::TokenRecord;

fn mk_bucket(id: &str, window: &str, frac: f64, reset_time: &str) -> QuotaBucket {
    QuotaBucket {
        bucket_id: id.into(),
        display_name: Some(id.into()),
        description: None,
        window: window.into(),
        remaining_fraction: frac,
        remaining_fraction_known: Some(true),
        reset_time: reset_time.into(),
    }
}

fn mk_account(idx: usize) -> AccountRecord {
    let now = 1_800_000_000i64;
    let mut acc = AccountRecord::new(
        format!("00000000-0000-4000-8000-{idx:012}"),
        format!("user{idx}@example.com"),
        TokenRecord {
            access_token: format!("ya29.tok-{idx}"),
            refresh_token: format!("1//rt-{idx}"),
            expires_in: 3600,
            expiry_timestamp: now + 3600,
            token_type: "Bearer".into(),
            id_token: None,
            oauth_client_key: None,
            granted_scopes: None,
            project_id: None,
            is_gcp_tos: true,
            is_unified: false,
            auth_method: None,
        },
        now - 7200,
    );
    acc.last_used = now - (idx as i64) * 300;
    acc
}

struct TestRender<'a> {
    accounts: &'a [AccountRecord],
    session_id: &'a SessionIdentity,
    backend_tag: &'a str,
    marked: &'a HashSet<String>,
    detail_view: bool,
    cursor_idx: usize,
    notice: Option<&'a str>,
    pending_input: Option<&'a PendingTuiInput>,
    pending_confirm: Option<&'a PendingTuiConfirm>,
    now_unix: i64,
}

impl<'a> TestRender<'a> {
    fn new(
        accounts: &'a [AccountRecord],
        session_id: &'a SessionIdentity,
        backend_tag: &'a str,
        marked: &'a HashSet<String>,
        now_unix: i64,
    ) -> Self {
        Self {
            accounts,
            session_id,
            backend_tag,
            marked,
            detail_view: false,
            cursor_idx: 0,
            notice: None,
            pending_input: None,
            pending_confirm: None,
            now_unix,
        }
    }

    fn render_with_meta(
        &self,
        scroll: &mut usize,
        detail_scroll: &mut usize,
        cols: u16,
        rows: u16,
    ) -> (String, FrameRenderMeta) {
        build_dashboard_frame_with_meta(
            &mut TuiFrameView {
                accounts: self.accounts,
                session_id: self.session_id,
                rotated_active_id: None,
                runtime_st: &RuntimeState::Idle,
                backend_tag: self.backend_tag,
                marked_ids: self.marked,
                detail_view: self.detail_view,
                detail_scroll,
                cursor_idx: self.cursor_idx,
                scroll_offset: scroll,
                transient_notice: self.notice,
                pending_input: self.pending_input,
                pending_confirm: self.pending_confirm,
                home_dir: Path::new("/tmp"),
                now_unix: self.now_unix,
            },
            cols,
            rows,
        )
    }

    fn render(
        &self,
        scroll: &mut usize,
        detail_scroll: &mut usize,
        cols: u16,
        rows: u16,
    ) -> String {
        self.render_with_meta(scroll, detail_scroll, cols, rows).0
    }
}

fn assert_bounds(frame: &str, cols: u16, rows: u16) -> Vec<&str> {
    let lines: Vec<&str> = if frame.is_empty() {
        Vec::new()
    } else {
        frame.split("\r\n").collect()
    };
    assert!(
        lines.len() <= rows as usize,
        "height {} > {rows}",
        lines.len()
    );
    for line in &lines {
        assert!(
            display_width(line) <= cols as usize,
            "width {} > {cols}: {line:?}",
            display_width(line)
        );
    }
    lines
}

#[test]
fn layout_threshold_matrix_and_confirmation_visibility_bounds() {
    let mut accounts = vec![mk_account(1), mk_account(2)];
    accounts[0].email = "active.long.example.user@example.com".into();
    let sess = SessionIdentity::Matched {
        account_id: accounts[0].id.clone(),
        email: accounts[0].email.clone(),
        expiry: "2099-01-01T00:00:00Z".into(),
    };
    let empty = HashSet::new();
    let now = 1_800_000_000i64;
    let export_confirm = PendingTuiConfirm::ExportBundle {
        account_ids: vec![accounts[0].id.clone()],
        all_accounts: false,
        output_path: PathBuf::from("./agy-export.json"),
    };
    let delete_active_confirm = PendingTuiConfirm::DeleteAccount {
        account_id: accounts[0].id.clone(),
        email: accounts[0].email.clone(),
        force_selected: false,
        clear_active_slot: true,
    };

    for (cols, rows) in [(0u16, 0u16), (0, 24), (80, 0)] {
        let (mut s, mut d) = (0, 0);
        let cfg = TestRender {
            pending_confirm: Some(&export_confirm),
            ..TestRender::new(&accounts, &sess, "file", &empty, now)
        };
        let (frame, meta) = cfg.render_with_meta(&mut s, &mut d, cols, rows);
        assert!(frame.is_empty());
        assert_eq!(meta.layout, TuiLayout::TooSmall);
        assert!(!meta.confirm_fully_shown);
        assert!(!export_confirm_warning_fits(cols as usize, rows as usize));
    }

    for (cols, rows, expected_layout, export_ok) in [
        (1u16, 1u16, TuiLayout::TooSmall, false),
        (40, 10, TuiLayout::TooSmall, false),
        (47, 12, TuiLayout::TooSmall, false),
        (48, 11, TuiLayout::TooSmall, false),
        (120, 11, TuiLayout::TooSmall, false),
        (48, 12, TuiLayout::CompactBorderless, false),
        (59, 12, TuiLayout::CompactBorderless, false),
        (59, 24, TuiLayout::CompactBorderless, false),
        (60, 12, TuiLayout::CompactBorderless, false),
        (60, 15, TuiLayout::CompactBorderless, false),
        (80, 15, TuiLayout::CompactBorderless, false),
        (60, 16, TuiLayout::CompactBordered, false),
        (72, 20, TuiLayout::CompactBordered, false),
        (79, 24, TuiLayout::CompactBordered, false),
        (80, 16, TuiLayout::CompactBordered, false),
        (80, 19, TuiLayout::CompactBordered, false),
        (120, 16, TuiLayout::CompactBordered, false),
        (80, 20, TuiLayout::Standard, false),
        (80, 23, TuiLayout::Standard, false),
        (80, 24, TuiLayout::Standard, true),
        (120, 24, TuiLayout::Standard, true),
        (151, 28, TuiLayout::Standard, true),
        (152, 28, TuiLayout::Standard, true),
    ] {
        assert_eq!(
            resolve_layout(cols as usize, rows as usize),
            expected_layout
        );
        assert_eq!(
            export_confirm_warning_fits(cols as usize, rows as usize),
            export_ok
        );
        for detail in [false, true] {
            let (mut s, mut d) = (0, 0);
            let cfg = TestRender {
                detail_view: detail,
                pending_confirm: Some(&export_confirm),
                ..TestRender::new(&accounts, &sess, "file", &empty, now)
            };
            let (frame, meta) = cfg.render_with_meta(&mut s, &mut d, cols, rows);
            let lines = assert_bounds(&frame, cols, rows);
            assert_eq!(meta.layout, expected_layout);
            assert_eq!(meta.confirm_fully_shown, export_ok);
            if expected_layout == TuiLayout::TooSmall {
                assert_eq!(lines.len(), 1);
                assert!(!frame.contains("PLAINTEXT"));
                if cols >= 40 {
                    assert!(frame.contains("need 48x12"));
                }
            } else if export_ok {
                assert!(frame.contains("PLAINTEXT tokens [y/N]"));
                assert!(frame.contains("agy-export.json"));
            }
        }
        if expected_layout != TuiLayout::TooSmall {
            let (mut s, mut d) = (0, 0);
            let cfg = TestRender {
                pending_confirm: Some(&delete_active_confirm),
                ..TestRender::new(&accounts, &sess, "file", &empty, now)
            };
            let (frame, meta) = cfg.render_with_meta(&mut s, &mut d, cols, rows);
            assert_bounds(&frame, cols, rows);
            assert!(
                meta.confirm_fully_shown,
                "delete confirm must fit at {cols}x{rows}"
            );
            assert!(frame.contains(&accounts[0].email));
            assert!(frame.contains("clear active agy slot"));
            assert!(frame.contains("[y/N]"));
        }
    }

    // Confirm state invalidation when live account state or active-slot consequence drifts.
    let snap = crate::store::repository::StoreSnapshot {
        index: crate::domain::account::StoreIndex::new(now),
        accounts: accounts.clone(),
    };
    assert!(confirm_matches_live_state(
        &delete_active_confirm,
        &snap,
        &sess
    ));
    let other_sess = SessionIdentity::Matched {
        account_id: accounts[1].id.clone(),
        email: accounts[1].email.clone(),
        expiry: "2099-01-01T00:00:00Z".into(),
    };
    assert!(!confirm_matches_live_state(
        &delete_active_confirm,
        &snap,
        &other_sess
    ));
    assert!(confirm_matches_live_state(
        &PendingTuiConfirm::DisableAll {
            account_ids: vec![accounts[0].id.clone(), accounts[1].id.clone()],
        },
        &snap,
        &sess
    ));
    assert!(!confirm_matches_live_state(
        &PendingTuiConfirm::DisableAll {
            account_ids: vec![accounts[0].id.clone()],
        },
        &snap,
        &sess
    ));
}

#[test]
fn supported_viewport_bounds_scrolling_height_and_unicode_truncation() {
    let now = 1_800_000_000i64;
    let mut accounts: Vec<AccountRecord> = (1..=18).map(mk_account).collect();
    accounts[0].email =
        "very.long.unicode.email.⌚🎉👩‍💻.example.address@subdomain.example.com".into();
    accounts[0].custom_label = Some("主号 🚀".into());
    accounts[6].disabled = true;
    accounts[9].validation_blocked = true;
    let three_pool_quota = QuotaObservation {
        last_updated: now - 600,
        source_env: QuotaSourceEnv::OfficialCli,
        summary_source_env: None,
        is_forbidden: false,
        models: Vec::new(),
        quota_groups: Some(vec![
            QuotaGroup {
                display_name: "Gemini 3.1".into(),
                description: None,
                buckets: vec![
                    mk_bucket("gemini-5h", "5h", 0.75, "2027-01-15T12:00:00Z"),
                    mk_bucket("gemini-weekly", "Weekly", 0.50, "2027-01-20T08:00:00Z"),
                ],
            },
            QuotaGroup {
                display_name: "Claude / GPT".into(),
                description: None,
                buckets: vec![
                    mk_bucket("3p-5h", "5h", 0.87, "2027-01-15T10:00:00Z"),
                    mk_bucket("3p-weekly", "Weekly", 0.36, "2027-01-19T08:00:00Z"),
                ],
            },
            QuotaGroup {
                display_name: "Gemini 4 Argon".into(),
                description: None,
                buckets: vec![mk_bucket(
                    "argon-weekly",
                    "Weekly",
                    0.94,
                    "2027-01-17T08:00:00Z",
                )],
            },
        ]),
    };
    accounts[8].quota = Some(three_pool_quota);
    let sess = SessionIdentity::Matched {
        account_id: accounts[8].id.clone(),
        email: accounts[8].email.clone(),
        expiry: "2099-01-01T00:00:00Z".into(),
    };
    let mut marked = HashSet::new();
    marked.insert(accounts[8].id.clone());

    // CompactBorderless 48x12 with 3 quota pools shows 5 visible account rows and tight quotas.
    let (mut s, mut d) = (0, 0);
    for cur in [0usize, 8, 17] {
        let cfg = TestRender {
            cursor_idx: cur,
            ..TestRender::new(&accounts, &sess, "file", &marked, now)
        };
        let (frame, meta) = cfg.render_with_meta(&mut s, &mut d, 48, 12);
        let lines = assert_bounds(&frame, 48, 12);
        assert_eq!(meta.layout, TuiLayout::CompactBorderless);
        assert!(lines.iter().any(|l| l.starts_with("Sel  #")));
        assert!(!frame.contains('┌'));
        assert!(
            frame.contains("Gemini")
                && frame.contains("Claude/GPT")
                && frame.contains("Argon")
                && frame.contains("Wk")
        );
        assert!(frame.contains(&format!("{}/18", cur + 1)));
        assert!(frame.contains('>'));
        assert!(frame.contains("1 marked"));
        let hdr_pos = lines
            .iter()
            .position(|l| l.starts_with("Sel  #"))
            .expect("missing borderless header");
        let keys_pos = lines
            .iter()
            .position(|l| l.starts_with("↑↓ Enter"))
            .expect("missing ultra-narrow keys line");
        assert_eq!(
            keys_pos - hdr_pos - 1,
            5,
            "48x12 with 3 pools must show 5 accounts:\n{frame}"
        );
    }

    // CompactBordered 60x16 renders a 5-column bordered table with compact 9-col Last Used (no `(dur)`).
    let (mut bs, mut bd) = (0, 0);
    let mut b_heights = HashSet::new();
    for cur in [0usize, 8, 17] {
        let cfg = TestRender {
            cursor_idx: cur,
            ..TestRender::new(&accounts, &sess, "file", &marked, now)
        };
        let (frame, meta) = cfg.render_with_meta(&mut bs, &mut bd, 60, 16);
        let lines = assert_bounds(&frame, 60, 16);
        assert_eq!(meta.layout, TuiLayout::CompactBordered);
        b_heights.insert(lines.len());
        assert!(lines.iter().any(|l| l.starts_with('┌') && l.ends_with('┐')));
        assert!(lines.iter().any(|l| l.starts_with('└') && l.ends_with('┘')));
        assert!(frame.contains("Email") && frame.contains("Last Used") && frame.contains("State"));
        assert!(!frame.contains("Last Used (dur)"));
        assert!(frame.contains(&format!("{}/18", cur + 1)));
    }
    assert_eq!(b_heights.len(), 1, "60x16 height must stay constant");

    // Standard viewports keep constant frame height across scroll positions and UUID >= 152 cols.
    for (cols, rows) in [(80u16, 20u16), (80, 24), (120, 24), (151, 28), (152, 28)] {
        let (mut s, mut d) = (0, 0);
        let mut heights = HashSet::new();
        for cur in [0, 3, 9, 17] {
            let cfg = TestRender {
                cursor_idx: cur,
                ..TestRender::new(&accounts, &sess, "dual", &marked, now)
            };
            let frame = cfg.render(&mut s, &mut d, cols, rows);
            let lines = assert_bounds(&frame, cols, rows);
            heights.insert(lines.len());
            assert!(frame.contains("Session [dual]"));
            if cols >= 152 {
                assert!(frame.contains("00000000-0000-4000-8000"));
            } else {
                assert!(!frame.contains("00000000-0000-4000-8000"));
            }
        }
        assert_eq!(
            heights.len(),
            1,
            "frame height must stay constant at {cols}x{rows}"
        );
    }

    let wide = truncate_to_cols("⌚🎉👩‍💻abcdef", 6);
    assert!(display_width(&wide) <= 6);
    assert_eq!(truncate_to_cols("abcdef", 1), "…");
    assert_eq!(truncate_to_cols("abcdef", 0), "");

    // Empty and single-account stores render cleanly across borderless, bordered compact, and standard.
    let empty_set = HashSet::new();
    let empty_sess = SessionIdentity::Uninitialized;
    for (cols, rows) in [(48u16, 12u16), (60, 16), (80, 24)] {
        let (mut s, mut d) = (0, 0);
        let empty_frame = TestRender::new(&[], &empty_sess, "app", &empty_set, now)
            .render(&mut s, &mut d, cols, rows);
        assert_bounds(&empty_frame, cols, rows);
        assert_eq!(s, 0);
        let single_frame = TestRender::new(&accounts[..1], &empty_sess, "file", &empty_set, now)
            .render(&mut s, &mut d, cols, rows);
        assert_bounds(&single_frame, cols, rows);
    }
}

#[test]
fn detail_card_quota_header_last_used_and_verify_blocked_notice_fit_80_cols() {
    let now = 1_800_000_000i64;
    let mut a1 = mk_account(1);
    a1.last_switched_in_at = Some(now - 3900);
    a1.quota = Some(QuotaObservation {
        last_updated: now - 600,
        source_env: QuotaSourceEnv::OfficialCli,
        summary_source_env: None,
        is_forbidden: false,
        models: Vec::new(),
        quota_groups: Some(vec![
            QuotaGroup {
                display_name: "Gemini 3.1".into(),
                description: Some("Gemini 3.1 Pro, Gemini 3 Flash".into()),
                buckets: vec![
                    mk_bucket("gemini-5h", "5h", 0.75, "2027-01-15T12:00:00Z"),
                    mk_bucket("gemini-weekly", "Weekly", 0.50, "2027-01-20T08:00:00Z"),
                ],
            },
            QuotaGroup {
                display_name: "Claude / GPT".into(),
                description: None,
                buckets: vec![mk_bucket(
                    "3p-weekly",
                    "Weekly",
                    1.0,
                    "2027-01-20T08:00:00Z",
                )],
            },
        ]),
    });
    let mut a2 = mk_account(2);
    a2.last_switched_in_at = Some(now - 7200);
    a2.last_switched_out_at = Some(now - 1800);
    a2.validation_blocked = true;

    assert_eq!(format_last_used_cell(&a1, true, now), "active (1h5m)");
    assert!(format_last_used_cell(&a2, false, now).contains("(1h30m)"));

    let accounts = vec![a1.clone(), a2.clone()];
    let sess = SessionIdentity::Matched {
        account_id: a1.id.clone(),
        email: a1.email.clone(),
        expiry: "2099-01-01T00:00:00Z".into(),
    };
    let mut marked = HashSet::new();
    marked.insert(a2.id.clone());

    let (mut s, mut d) = (0, 0);
    let mut cfg = TestRender::new(&accounts, &sess, "file", &marked, now);
    let list_frame = cfg.render(&mut s, &mut d, 80, 24);
    assert_bounds(&list_frame, 80, 24);
    assert!(list_frame.contains("Marked (1):"));

    cfg.detail_view = true;
    let detail_frame = cfg.render(&mut s, &mut d, 80, 24);
    let dlines = assert_bounds(&detail_frame, 80, 24);
    assert!(dlines
        .iter()
        .any(|l| l.starts_with('┌') && l.ends_with('┐')));
    assert!(detail_frame.contains("Gemini"));
    assert!(detail_frame.contains("Claude/GPT"));

    // Borderless 48x12 detail wraps verify-blocked warning; 60x16 renders a bordered detail card.
    let compact_detail_cfg = TestRender {
        detail_view: true,
        cursor_idx: 1,
        ..TestRender::new(&accounts, &sess, "file", &marked, now)
    };
    let (mut cs, mut cd) = (0, 0);
    let compact_detail = compact_detail_cfg.render(&mut cs, &mut cd, 48, 12);
    assert_bounds(&compact_detail, 48, 12);
    assert!(compact_detail.contains("VALIDATION_REQUIRED"));
    assert!(compact_detail.contains("press r"));
    assert!(!compact_detail.contains('┌'));

    let (mut bs, mut bd) = (0, 0);
    let (bordered_detail, b_meta) = compact_detail_cfg.render_with_meta(&mut bs, &mut bd, 60, 16);
    let bd_lines = assert_bounds(&bordered_detail, 60, 16);
    assert_eq!(b_meta.layout, TuiLayout::CompactBordered);
    assert!(bd_lines
        .iter()
        .any(|l| l.starts_with('┌') && l.ends_with('┐')));
    assert!(bordered_detail.contains("VALIDATION_REQUIRED"));

    // Active account compact detail shows readable quota percentage and reset at 60 cols.
    let active_detail_lines =
        detail::build_account_detail_lines(&accounts[0], true, false, now, 60);
    assert!(active_detail_lines.iter().all(|l| display_width(l) <= 60));
    assert!(active_detail_lines
        .iter()
        .any(|l| l.contains("Gemini") && l.contains("50%")));
    assert!(active_detail_lines
        .iter()
        .any(|l| l.contains("5h") && l.contains("75%")));

    // Transient status TTL expiry & r-refresh dormant guard
    let mut ts = TransientStatus::default();
    let t0 = Instant::now();
    ts.set_info("ok".into(), t0);
    assert!(!ts.expire_if_due(t0 + Duration::from_secs(1)));
    assert!(ts.expire_if_due(t0 + TRANSIENT_INFO_TTL));
    assert!(resolve_r_refresh_target(&accounts, &sess, None, 0).is_ok());
    assert_eq!(
        resolve_r_refresh_target(&accounts, &sess, None, 1).unwrap_err(),
        TUI_DORMANT_REFRESH_HINT
    );

    // Verify-blocked switch status notice fits 60 columns with `press r` before email/UUID.
    let out = crate::switching::executor::SwitchOutcome {
        dry_run: false,
        previous_selected_id: Some(a1.id),
        target_account_id: "acc-2".into(),
        target_email: "very.long.email.address@subdomain.example.com".into(),
        token_refreshed: false,
        refresh_token_rotated: false,
        runtime_warning: None,
        validation_blocked: true,
        validation_warning: None,
    };
    let notice = format_tui_switch_status_notice(&out);
    let status_60 = truncate_to_cols(&format!("Status: {notice}"), 60);
    assert!(status_60.contains("verify-blocked") && status_60.contains("press r"));
    assert!(display_width(&status_60) <= 60);

    // Running-process switch notice fits 60 columns with new-vs-running timing before email/UUID.
    let running_out = crate::switching::executor::SwitchOutcome {
        validation_blocked: false,
        runtime_warning: Some("running agy detected".into()),
        target_account_id: "00000000-0000-4000-8000-000000000002".into(),
        ..out
    };
    let running_60 = truncate_to_cols(
        &format!("Status: {}", format_tui_switch_status_notice(&running_out)),
        60,
    );
    assert!(running_60.contains("new agy uses this") && running_60.contains("running keeps old"));
    assert!(display_width(&running_60) <= 60);

    // Secret-looking export path is redacted in footer and long label keeps cursor tail visible.
    let inp = PendingTuiInput::ExportPath {
        account_ids: vec!["acc-1".into()],
        all_accounts: false,
        scope_label: "1 account".into(),
        buffer: "1//0gSUPER_SECRET_REFRESH_TOKEN_VALUE_1234567890".into(),
    };
    let footer = build_input_footer(&inp, Path::new("/tmp"), 60, 2).join("\n");
    assert!(footer.contains("[REDACTED]") && !footer.contains("SUPER_SECRET"));
    let tail = tail_with_cursor("0123456789abcdefghijklmnopqrstuvwxyz_tail_end", 16);
    assert!(display_width(&tail) <= 16 && tail.ends_with("tail_end_"));
}

#[test]
fn tui_delete_active_account_preserves_journal_on_partial_commit() {
    use crate::paths::HeadlessPaths;
    use crate::session::backend::{
        BackendPreWriteSnapshot, BackendReplicaInspection, FileSessionBackend,
    };
    use crate::session::payload::serialize_session_payload_for_account;

    struct DualClearFailBackend;
    impl CredentialBackend for DualClearFailBackend {
        fn name(&self) -> &'static str {
            "dual"
        }
        fn uses_keyring(&self) -> bool {
            true
        }
        fn inspect_slot(&self, paths: &HeadlessPaths) -> SlotInspectState {
            FileSessionBackend.inspect_slot(paths)
        }
        fn inspect_replicas(&self, paths: &HeadlessPaths) -> BackendReplicaInspection {
            let f = self.inspect_slot(paths);
            BackendReplicaInspection {
                backend_name: "dual",
                uses_keyring: true,
                uses_file: true,
                keyring: Some(f.clone()),
                keyring_mode: Some(crate::session::slotted::SlotMode::Legacy),
                keyring_has_unified_residue: false,
                keyring_all_collections_uniform: true,
                file: f,
                file_mode: crate::session::slotted::SlotMode::Legacy,
                file_has_unified_residue: false,
            }
        }
        fn snapshot_replicas_before_write(
            &self,
            paths: &HeadlessPaths,
        ) -> CliResult<BackendPreWriteSnapshot> {
            let fb = FileSessionBackend::read_initialized_slot_bytes(paths)?;
            Ok(BackendPreWriteSnapshot {
                backend_name: "dual",
                uses_keyring: true,
                uses_file: true,
                keyring_bytes: fb.clone(),
                keyring_mode: Some(crate::session::slotted::SlotMode::Legacy),
                keyring_uniform: true,
                file_bytes: fb,
                file_mode: crate::session::slotted::SlotMode::Legacy,
            })
        }
        fn write_slot(&self, paths: &HeadlessPaths, payload: &str) -> CliResult<()> {
            FileSessionBackend.write_slot(paths, payload)
        }
        fn remove_slot(&self, _paths: &HeadlessPaths) -> CliResult<()> {
            Err(CliError::partial_commit(
                "recovery_incomplete",
                "simulated NoReply",
            ))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let paths = HeadlessPaths::with_explicit(
        tmp.path().join("home"),
        tmp.path().join("data"),
        tmp.path().join("cache"),
    );
    std::fs::create_dir_all(&paths.active_slot_dir).unwrap();
    let repo = StoreRepository::new(paths.clone());
    let a1 = mk_account(1);
    repo.with_write_lock(|tx| tx.upsert_account(a1.clone(), true, 100))
        .unwrap();
    FileSessionBackend
        .write_slot(&paths, &serialize_session_payload_for_account(&a1).unwrap())
        .unwrap();

    let mut cursor = 0usize;
    let mut status = TransientStatus::default();
    let ok = delete_account_in_tui(
        &repo,
        &DualClearFailBackend,
        &a1.id,
        true,
        true,
        &mut cursor,
        &mut status,
    );
    assert!(!ok);
    assert!(status.active_text().unwrap_or("").contains("Delete error:"));
    assert!(paths.switch_journal_file().exists());
    assert!(repo.read_account_unchecked(&a1.id).is_ok());
}

#[test]
fn delete_confirm_invalidates_when_empty_slot_becomes_active() {
    let now = 1_800_000_000i64;
    let accounts = vec![mk_account(1), mk_account(2)];
    let mut index = crate::domain::account::StoreIndex::new(now);
    index.selected_account_id = Some(accounts[0].id.clone());
    let snap = crate::store::repository::StoreSnapshot {
        index,
        accounts: accounts.clone(),
    };
    let empty_slot = SessionIdentity::Uninitialized;
    let active_a1 = SessionIdentity::Matched {
        account_id: accounts[0].id.clone(),
        email: accounts[0].email.clone(),
        expiry: "2099-01-01T00:00:00Z".into(),
    };
    let confirm = PendingTuiConfirm::DeleteAccount {
        account_id: accounts[0].id.clone(),
        email: accounts[0].email.clone(),
        force_selected: is_index_selected(&snap, &accounts[0].id),
        clear_active_slot: active_slot_owner_id(&empty_slot) == Some(accounts[0].id.as_str()),
    };
    let footer = build_confirm_footer(&confirm, 60, 12, 6);
    assert!(footer.confirm_fully_shown && !footer.lines.join("\n").contains("clear active"));
    assert!(confirm_matches_live_state(&confirm, &snap, &empty_slot));
    assert!(!confirm_matches_live_state(&confirm, &snap, &active_a1));

    let batch = PendingTuiConfirm::DeleteMarked {
        account_ids: vec![accounts[0].id.clone(), accounts[1].id.clone()],
        force_selected_id: Some(accounts[0].id.clone()),
        clear_slot_account_id: None,
    };
    assert!(confirm_matches_live_state(&batch, &snap, &empty_slot));
    assert!(!confirm_matches_live_state(&batch, &snap, &active_a1));
}

#[test]
fn bulk_disable_and_export_all_confirm_bind_exact_account_id_sets() {
    let now = 1_800_000_000i64;
    let mk_snap = |accs: Vec<AccountRecord>| crate::store::repository::StoreSnapshot {
        index: crate::domain::account::StoreIndex::new(now),
        accounts: accs,
    };
    let (mut a1, mut a2) = (mk_account(1), mk_account(2));
    a2.disabled = true;
    let sess = SessionIdentity::Uninitialized;
    let dis_all = PendingTuiConfirm::DisableAll {
        account_ids: vec![a1.id.clone()],
    };
    let dis_mk = PendingTuiConfirm::DisableMarked {
        marked_ids: vec![a1.id.clone(), a2.id.clone()],
        enabled_ids: vec![a1.id.clone()],
    };
    let exp_all = PendingTuiConfirm::ExportBundle {
        account_ids: vec![a1.id.clone(), a2.id.clone()],
        all_accounts: true,
        output_path: PathBuf::from("./all.json"),
    };
    let exp_one = PendingTuiConfirm::ExportBundle {
        account_ids: vec![a1.id.clone()],
        all_accounts: false,
        output_path: PathBuf::from("./one.json"),
    };
    let init = mk_snap(vec![a1.clone(), a2.clone()]);
    assert!(confirm_matches_live_state(&dis_all, &init, &sess));
    assert!(confirm_matches_live_state(&dis_mk, &init, &sess));
    assert!(confirm_matches_live_state(&exp_all, &init, &sess));

    // Reordering keeps set-bound confirmations valid; equal-count swap invalidates both disable confirms.
    let reordered = mk_snap(vec![a2.clone(), a1.clone()]);
    assert!(confirm_matches_live_state(&dis_all, &reordered, &sess));
    assert!(confirm_matches_live_state(&exp_all, &reordered, &sess));
    a1.disabled = true;
    a2.disabled = false;
    let swapped = mk_snap(vec![a1.clone(), a2.clone()]);
    assert!(!confirm_matches_live_state(&dis_all, &swapped, &sess));
    assert!(!confirm_matches_live_state(&dis_mk, &swapped, &sess));

    // Adding a 3rd account invalidates O (all_accounts) export but not single-account o export.
    let added = mk_snap(vec![a1, a2, mk_account(3)]);
    assert!(!confirm_matches_live_state(&exp_all, &added, &sess));
    assert!(confirm_matches_live_state(&exp_one, &added, &sess));
}

#[test]
fn export_confirm_wrapping_preserves_consecutive_spaces_in_long_paths() {
    let single_sp =
        "./Team Files/Archives/Shared project backup for December 2026 with account labels.json";
    let double_sp =
        "./Team  Files/Archives/Shared project backup for December 2026 with account labels.json";
    let c1 = PendingTuiConfirm::ExportBundle {
        account_ids: vec!["acc-1".into()],
        all_accounts: false,
        output_path: PathBuf::from(single_sp),
    };
    let c2 = PendingTuiConfirm::ExportBundle {
        account_ids: vec!["acc-1".into()],
        all_accounts: false,
        output_path: PathBuf::from(double_sp),
    };
    let f1 = build_confirm_footer(&c1, 80, 24, 6);
    let f2 = build_confirm_footer(&c2, 80, 24, 6);
    assert!(f1.confirm_fully_shown && f2.confirm_fully_shown);
    assert_ne!(f1.lines, f2.lines);
    let reconstruct = |lines: &[String]| -> String {
        lines[1..]
            .iter()
            .enumerate()
            .map(|(i, l)| {
                if i == 0 {
                    l.strip_prefix("To: ").unwrap()
                } else {
                    l.strip_prefix("  > ").unwrap()
                }
            })
            .collect()
    };
    assert_eq!(reconstruct(&f1.lines), single_sp);
    assert_eq!(reconstruct(&f2.lines), double_sp);
    assert!(!build_confirm_footer(&c2, 80, 24, 2).confirm_fully_shown);
}

#[test]
fn compact_bordered_table_keeps_email_width_with_verify_blocked_state() {
    let mut a = vec![mk_account(10000), mk_account(2), mk_account(3)];
    (a[1].validation_blocked, a[2].disabled) = (true, true);
    let (s, mk) = (SessionIdentity::Uninitialized, HashSet::new());
    let f = TestRender::new(&a, &s, "file", &mk, 1000).render(&mut 0, &mut 0, 60, 16);
    assert!(assert_bounds(&f, 60, 16).len() <= 16 && f.contains("user10000@example.com"));
    assert!(f.contains("verify") && !f.contains("verify-blocked"));
}
