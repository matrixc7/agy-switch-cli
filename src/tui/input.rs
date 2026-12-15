use super::*;

pub(super) enum NormalKeyAction {
    Quit,
    Redraw,
    Noop,
}

pub(super) struct NormalKeyCtx<'a> {
    pub(super) repo: &'a StoreRepository,
    pub(super) backend: &'a dyn CredentialBackend,
    pub(super) snap: &'a crate::store::repository::StoreSnapshot,
    pub(super) session_id: &'a crate::domain::account::SessionIdentity,
    pub(super) live_size: (usize, usize),
    pub(super) cursor_idx: &'a mut usize,
    pub(super) detail_view: &'a mut bool,
    pub(super) detail_scroll: &'a mut usize,
    pub(super) marked_ids: &'a mut HashSet<String>,
    pub(super) transient_status: &'a mut TransientStatus,
    pub(super) pending_input: &'a mut Option<PendingTuiInput>,
    pub(super) pending_confirm: &'a mut Option<PendingTuiConfirm>,
}

pub(super) struct TuiUiRefs<'a> {
    pub(super) cursor_idx: &'a mut usize,
    pub(super) scroll_offset: &'a mut usize,
    pub(super) detail_view: &'a mut bool,
    pub(super) detail_scroll: &'a mut usize,
    pub(super) marked_ids: &'a mut HashSet<String>,
    pub(super) transient_status: &'a mut TransientStatus,
    pub(super) pending_confirm: &'a mut Option<PendingTuiConfirm>,
    pub(super) last_frame: &'a mut Option<FrameRenderMeta>,
    pub(super) hidden_too_small: &'a mut bool,
    pub(super) pending_input: &'a mut Option<PendingTuiInput>,
}

pub(super) fn handle_detail_key(
    code: KeyCode,
    account_count: usize,
    cursor_idx: &mut usize,
    detail_view: &mut bool,
    detail_scroll: &mut usize,
) -> bool {
    match code {
        KeyCode::Char('i') | KeyCode::Esc => {
            *detail_view = false;
            *detail_scroll = 0;
        }
        KeyCode::Left if *cursor_idx > 0 => {
            *cursor_idx -= 1;
            *detail_scroll = 0;
        }
        KeyCode::Right if *cursor_idx + 1 < account_count => {
            *cursor_idx += 1;
            *detail_scroll = 0;
        }
        KeyCode::Up => *detail_scroll = detail_scroll.saturating_sub(1),
        KeyCode::Down => *detail_scroll = detail_scroll.saturating_add(1),
        KeyCode::PageUp => *detail_scroll = detail_scroll.saturating_sub(5),
        KeyCode::PageDown => *detail_scroll = detail_scroll.saturating_add(5),
        KeyCode::Home | KeyCode::Char('g') => *detail_scroll = 0,
        KeyCode::End | KeyCode::Char('G') => *detail_scroll = usize::MAX,
        _ => return false,
    }
    true
}

pub(super) fn handle_normal_key(code: KeyCode, ctx: &mut NormalKeyCtx<'_>) -> NormalKeyAction {
    match code {
        KeyCode::Esc => {
            if !ctx.marked_ids.is_empty() {
                ctx.marked_ids.clear();
            } else {
                return NormalKeyAction::Quit;
            }
        }
        KeyCode::Char('i') => {
            if ctx.snap.accounts.is_empty() {
                ctx.transient_status
                    .set_info("No account to inspect.".into(), Instant::now());
            } else {
                *ctx.detail_view = true;
                *ctx.detail_scroll = 0;
            }
        }
        KeyCode::Char(ch @ ('o' | 'O')) => {
            if !export_confirm_warning_fits(ctx.live_size.0, ctx.live_size.1) {
                ctx.transient_status.set_error(
                    format!(
                        "Export needs >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} for PLAINTEXT warning."
                    ),
                    Instant::now(),
                );
                return NormalKeyAction::Redraw;
            }
            let (targets, from_marked) = if ch == 'O' {
                (ctx.snap.accounts.iter().collect::<Vec<_>>(), false)
            } else {
                resolve_tui_targets(&ctx.snap.accounts, *ctx.cursor_idx, ctx.marked_ids)
            };
            if targets.is_empty() {
                ctx.transient_status
                    .set_info("No accounts to export.".into(), Instant::now());
            } else {
                let cwd =
                    std::env::current_dir().unwrap_or_else(|_| ctx.repo.paths().home_dir.clone());
                let default_path =
                    default_tui_export_path(&cwd, crate::domain::clock::current_unix_seconds());
                let scope_label = if ch == 'O' {
                    format!("all {} account(s)", targets.len())
                } else if from_marked {
                    format!("{} marked account(s)", targets.len())
                } else {
                    terminal_text(&targets[0].email)
                };
                *ctx.pending_input = Some(PendingTuiInput::ExportPath {
                    account_ids: targets.iter().map(|a| a.id.clone()).collect(),
                    all_accounts: ch == 'O',
                    scope_label,
                    buffer: default_path,
                });
            }
        }
        KeyCode::Home | KeyCode::Char('g') => *ctx.cursor_idx = 0,
        KeyCode::End | KeyCode::Char('G') if !ctx.snap.accounts.is_empty() => {
            *ctx.cursor_idx = ctx.snap.accounts.len() - 1;
        }
        KeyCode::PageUp => *ctx.cursor_idx = ctx.cursor_idx.saturating_sub(5),
        KeyCode::PageDown if !ctx.snap.accounts.is_empty() => {
            *ctx.cursor_idx = (*ctx.cursor_idx + 5).min(ctx.snap.accounts.len() - 1);
        }
        KeyCode::Char(ch @ ('[' | ']')) => reorder_selected_in_tui(
            ctx.repo,
            ctx.backend,
            &ctx.snap.accounts,
            ctx.cursor_idx,
            ch == '[',
            ctx.transient_status,
        ),
        KeyCode::Up => *ctx.cursor_idx = ctx.cursor_idx.saturating_sub(1),
        KeyCode::Down if *ctx.cursor_idx + 1 < ctx.snap.accounts.len() => *ctx.cursor_idx += 1,
        KeyCode::Char(ch @ ('e' | 'd')) => {
            let disable = ch == 'd';
            let (targets, from_marked) =
                resolve_tui_targets(&ctx.snap.accounts, *ctx.cursor_idx, ctx.marked_ids);
            if from_marked && targets.len() >= 2 {
                let ids: Vec<String> = targets.iter().map(|a| a.id.clone()).collect();
                if disable {
                    let enabled_ids: Vec<String> = targets
                        .iter()
                        .filter(|a| !a.disabled)
                        .map(|a| a.id.clone())
                        .collect();
                    if enabled_ids.is_empty() {
                        ctx.transient_status.set_info(
                            format!(
                                "All {} marked account(s) are already disabled.",
                                targets.len()
                            ),
                            Instant::now(),
                        );
                    } else {
                        *ctx.pending_confirm = Some(PendingTuiConfirm::DisableMarked {
                            marked_ids: ids,
                            enabled_ids,
                        });
                    }
                } else {
                    set_accounts_disabled_in_tui(
                        ctx.repo,
                        ctx.backend,
                        Some(&ids),
                        true,
                        false,
                        ctx.transient_status,
                    );
                }
            } else if let Some(target) = targets.first().copied() {
                let now_unix = crate::domain::clock::current_unix_seconds();
                let res = reconcile_pending_journal_before_write(ctx.repo, ctx.backend, now_unix)
                    .and_then(|_| {
                        ctx.repo.with_write_lock(|tx| {
                            if disable {
                                tx.mark_account_disabled(
                                    &target.id,
                                    DisableReasonCode::Manual,
                                    Some("Disabled in TUI".into()),
                                    now_unix,
                                )
                            } else {
                                tx.mark_account_enabled(&target.id)
                            }
                        })
                    });
                let done_at = Instant::now();
                let verb = if disable { "Disabled" } else { "Enabled" };
                match res {
                    Ok(_) => ctx
                        .transient_status
                        .set_info(format!("{verb} {}.", terminal_text(&target.email)), done_at),
                    Err(e) => ctx
                        .transient_status
                        .set_error(format!("Error: {}", terminal_text(&e.message)), done_at),
                }
            }
        }
        KeyCode::Char('E') => {
            if ctx.snap.accounts.is_empty() {
                ctx.transient_status
                    .set_info("No accounts to enable.".into(), Instant::now());
            } else {
                set_accounts_disabled_in_tui(
                    ctx.repo,
                    ctx.backend,
                    None,
                    false,
                    false,
                    ctx.transient_status,
                );
            }
        }
        KeyCode::Char('D') => {
            if ctx.snap.accounts.is_empty() {
                ctx.transient_status
                    .set_info("No accounts to disable.".into(), Instant::now());
            } else {
                let enabled_ids: Vec<String> = ctx
                    .snap
                    .accounts
                    .iter()
                    .filter(|a| !a.disabled)
                    .map(|a| a.id.clone())
                    .collect();
                if enabled_ids.is_empty() {
                    ctx.transient_status
                        .set_info("All accounts are already disabled.".into(), Instant::now());
                } else {
                    *ctx.pending_confirm = Some(PendingTuiConfirm::DisableAll {
                        account_ids: enabled_ids,
                    });
                }
            }
        }
        KeyCode::Char('x') | KeyCode::Delete => {
            let (targets, from_marked) =
                resolve_tui_targets(&ctx.snap.accounts, *ctx.cursor_idx, ctx.marked_ids);
            let slot_owner = active_slot_owner_id(ctx.session_id);
            if targets.is_empty() {
                ctx.transient_status
                    .set_info("No accounts to delete.".into(), Instant::now());
            } else if from_marked && targets.len() >= 2 {
                *ctx.pending_confirm = Some(PendingTuiConfirm::DeleteMarked {
                    force_selected_id: targets
                        .iter()
                        .find(|t| is_index_selected(ctx.snap, &t.id))
                        .map(|t| t.id.clone()),
                    clear_slot_account_id: slot_owner
                        .filter(|aid| targets.iter().any(|t| t.id == *aid))
                        .map(str::to_owned),
                    account_ids: targets.iter().map(|a| a.id.clone()).collect(),
                });
            } else if let Some(target) = targets.first().copied() {
                *ctx.pending_confirm = Some(PendingTuiConfirm::DeleteAccount {
                    account_id: target.id.clone(),
                    email: target.email.clone(),
                    force_selected: is_index_selected(ctx.snap, &target.id),
                    clear_active_slot: slot_owner == Some(target.id.as_str()),
                });
            }
        }
        _ => return NormalKeyAction::Noop,
    }
    NormalKeyAction::Redraw
}

pub(super) fn invalidate_prompts_on_resize(
    live_size: (usize, usize),
    pending_confirm: &mut Option<PendingTuiConfirm>,
    pending_input: &mut Option<PendingTuiInput>,
    transient_status: &mut TransientStatus,
) {
    let too_small = resolve_layout(live_size.0, live_size.1) == TuiLayout::TooSmall;
    if pending_confirm.take().is_some() && !too_small {
        transient_status.set_info("Confirmation canceled after resize.".into(), Instant::now());
    }
    if too_small {
        *pending_input = None;
    } else if matches!(pending_input, Some(PendingTuiInput::ExportPath { .. }))
        && !export_confirm_warning_fits(live_size.0, live_size.1)
    {
        *pending_input = None;
        transient_status.set_error(
            format!(
                "Export canceled: terminal requires >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} to display PLAINTEXT warning."
            ),
            Instant::now(),
        );
    }
}

pub(super) fn prune_pending_prompts(
    snap: &crate::store::repository::StoreSnapshot,
    session_id: &crate::domain::account::SessionIdentity,
    live_size: (usize, usize),
    pending_input: &mut Option<PendingTuiInput>,
    pending_confirm: &mut Option<PendingTuiConfirm>,
    transient_status: &mut TransientStatus,
) {
    let accounts = &snap.accounts;
    if accounts.is_empty() {
        *pending_confirm = None;
        *pending_input = None;
        return;
    }
    match pending_input {
        Some(PendingTuiInput::EditLabel { account_id, .. }) => {
            if !accounts.iter().any(|a| &a.id == account_id) {
                *pending_input = None;
            }
        }
        Some(PendingTuiInput::ExportPath {
            account_ids,
            all_accounts,
            ..
        }) => {
            let targets_ok = if *all_accounts {
                let live_all: HashSet<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
                id_slice_matches_set(account_ids, &live_all)
            } else {
                !account_ids.is_empty()
                    && account_ids
                        .iter()
                        .all(|id| accounts.iter().any(|a| &a.id == id))
            };
            if !targets_ok || !export_confirm_warning_fits(live_size.0, live_size.1) {
                *pending_input = None;
            }
        }
        None => {}
    }
    if let Some(confirm) = pending_confirm.as_ref() {
        let export_ok = !matches!(confirm, PendingTuiConfirm::ExportBundle { .. })
            || export_confirm_warning_fits(live_size.0, live_size.1);
        if !export_ok || !confirm_matches_live_state(confirm, snap, session_id) {
            *pending_confirm = None;
            transient_status.set_info(
                "Canceled confirmation: target changed; please retry.".into(),
                Instant::now(),
            );
        }
    }
}

pub(super) fn drain_pending_input(
    mut inp: PendingTuiInput,
    first_key: event::KeyEvent,
    expected_size: (usize, usize),
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    ui: &mut TuiUiRefs<'_>,
) -> CliResult<bool> {
    let mut current_key = first_key;
    let mut drained = 0usize;
    loop {
        let live_size = query_live_terminal_size().unwrap_or((0, 0));
        if live_size != expected_size
            || resolve_layout(live_size.0, live_size.1) == TuiLayout::TooSmall
        {
            *ui.pending_input = Some(inp);
            invalidate_prompts_on_resize(
                live_size,
                ui.pending_confirm,
                ui.pending_input,
                ui.transient_status,
            );
            *ui.last_frame = None;
            break;
        }
        match apply_pending_input_key(
            inp,
            current_key,
            repo,
            backend,
            ui.pending_confirm,
            ui.transient_status,
        ) {
            InputKeyOutcome::Continue(next_inp) => {
                inp = next_inp;
            }
            InputKeyOutcome::Finished => {
                if ui.pending_confirm.is_some() {
                    *ui.last_frame = None;
                }
                break;
            }
        }
        if drained >= 1024 || !event::poll(Duration::ZERO).unwrap_or(false) {
            *ui.pending_input = Some(inp);
            break;
        }
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c' | 'C'))
                {
                    return Ok(true);
                }
                current_key = k;
                drained += 1;
            }
            Ok(Event::Resize(_, _)) => {
                let next_size = query_live_terminal_size().unwrap_or((0, 0));
                *ui.pending_input = Some(inp);
                invalidate_prompts_on_resize(
                    next_size,
                    ui.pending_confirm,
                    ui.pending_input,
                    ui.transient_status,
                );
                *ui.last_frame = None;
                break;
            }
            Ok(_) => {
                *ui.pending_input = Some(inp);
                break;
            }
            Err(e) => {
                return Err(CliError::io(
                    "tui_read_error",
                    format!("TUI event read error: {e}"),
                ));
            }
        }
    }
    Ok(false)
}

pub(super) fn handle_pending_confirm(
    pending: PendingTuiConfirm,
    key: event::KeyEvent,
    rendered_frame: FrameRenderMeta,
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    ui: &mut TuiUiRefs<'_>,
) {
    let confirmed = matches!(key.code, KeyCode::Char('y' | 'Y'))
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if !confirmed {
        let msg = match pending {
            PendingTuiConfirm::DeleteAccount { .. } => "Canceled account deletion.",
            PendingTuiConfirm::DeleteMarked { .. } => "Canceled deleting marked accounts.",
            PendingTuiConfirm::DisableAll { .. } => "Canceled disabling all accounts.",
            PendingTuiConfirm::DisableMarked { .. } => "Canceled disabling marked accounts.",
            PendingTuiConfirm::ExportBundle { .. } => "Canceled export.",
        };
        ui.transient_status.set_info(msg.into(), Instant::now());
        return;
    }

    let live_size = query_live_terminal_size().unwrap_or((0, 0));
    if !rendered_frame.confirm_fully_shown
        || rendered_frame.layout == TuiLayout::TooSmall
        || rendered_frame.size != live_size
    {
        *ui.last_frame = None;
        ui.transient_status.set_error(
            "Confirmation canceled: terminal changed before confirmation completed.".into(),
            Instant::now(),
        );
        return;
    }

    if matches!(pending, PendingTuiConfirm::ExportBundle { .. })
        && !export_confirm_warning_fits(live_size.0, live_size.1)
    {
        ui.transient_status.set_error(
            format!(
                "Export canceled: terminal requires >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} to display PLAINTEXT warning."
            ),
            Instant::now(),
        );
        return;
    }

    let live_matches = repo.read_snapshot().ok().is_some_and(|snap| {
        let sess = resolve_session_identity(&backend.inspect_slot(repo.paths()), &snap);
        confirm_matches_live_state(&pending, &snap, &sess)
    });
    if !live_matches {
        ui.transient_status.set_error(
            "Confirmation canceled: account state changed; please review and retry.".into(),
            Instant::now(),
        );
        return;
    }

    match pending {
        PendingTuiConfirm::DeleteAccount {
            account_id,
            force_selected,
            clear_active_slot,
            ..
        } => {
            if delete_account_in_tui(
                repo,
                backend,
                &account_id,
                force_selected,
                clear_active_slot,
                ui.cursor_idx,
                ui.transient_status,
            ) {
                ui.marked_ids.remove(&account_id);
            }
        }
        PendingTuiConfirm::DeleteMarked {
            account_ids,
            force_selected_id,
            clear_slot_account_id,
        } => {
            for id in delete_marked_accounts_in_tui(
                repo,
                backend,
                &account_ids,
                force_selected_id.as_deref(),
                clear_slot_account_id.as_deref(),
                ui.cursor_idx,
                ui.transient_status,
            ) {
                ui.marked_ids.remove(&id);
            }
        }
        PendingTuiConfirm::DisableAll { account_ids } => {
            set_accounts_disabled_in_tui(
                repo,
                backend,
                Some(&account_ids),
                false,
                true,
                ui.transient_status,
            );
        }
        PendingTuiConfirm::DisableMarked { enabled_ids, .. } => {
            set_accounts_disabled_in_tui(
                repo,
                backend,
                Some(&enabled_ids),
                true,
                true,
                ui.transient_status,
            );
        }
        PendingTuiConfirm::ExportBundle {
            account_ids,
            output_path,
            ..
        } => {
            export_accounts_in_tui(repo, &output_path, &account_ids, ui.transient_status);
        }
    }
}

/// Drain any unread raw bytes trapped in the kernel TTY input queue when `crossterm`'s
/// edge-triggered `mio` loop returns `Event::Resize` before consuming a co-ready `TTY_TOKEN`.
/// Opens an independent `O_NONBLOCK` file description via `/proc/self/fd/0` (zero `unsafe`,
/// never alters fd `0` flags or `termios`).
fn drain_kernel_stdin_nonblocking() -> bool {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let Ok(mut tty) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open("/proc/self/fd/0")
    else {
        return false;
    };
    let mut saw_quit = false;
    let mut in_escape = false;
    let mut buf = [0u8; 256];
    for _ in 0..16 {
        match tty.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == 0x03 || b == 0x04 {
                        saw_quit = true;
                    } else if b == 0x1b {
                        in_escape = true;
                    } else if in_escape {
                        if b.is_ascii_alphabetic() || b == b'~' {
                            in_escape = false;
                        }
                    } else if b == b'q' {
                        saw_quit = true;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    saw_quit
}

/// Discard buffered non-quit input events queued while the dashboard was hidden in `TooSmall`.
/// Returns `true` if a quit key (`Ctrl+C`, `Ctrl+D`, or plain `q`) was encountered.
pub(super) fn drain_hidden_period_keys() -> bool {
    let mut saw_quit = false;
    while event::poll(Duration::ZERO).unwrap_or(false) {
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                let is_quit = (k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c' | 'C' | 'd' | 'D')))
                    || (!k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && k.code == KeyCode::Char('q'));
                if is_quit {
                    saw_quit = true;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    if drain_kernel_stdin_nonblocking() {
        saw_quit = true;
    }
    saw_quit
}
