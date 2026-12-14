use super::*;

pub(super) struct TuiLiveFrame<'a> {
    pub(super) repo: &'a StoreRepository,
    pub(super) backend: &'a dyn CredentialBackend,
    pub(super) accounts: &'a [crate::domain::account::AccountRecord],
    pub(super) session_id: &'a crate::domain::account::SessionIdentity,
    pub(super) rotated_active_id: Option<&'a str>,
    pub(super) runtime_st: &'a crate::domain::account::RuntimeState,
    pub(super) marked_ids: &'a HashSet<String>,
    pub(super) detail_view: bool,
    pub(super) cursor_idx: usize,
}

impl TuiLiveFrame<'_> {
    pub(super) fn redraw(
        &self,
        detail_scroll: &mut usize,
        scroll_offset: &mut usize,
        notice: Option<&str>,
    ) {
        let _ = render_dashboard_full(&mut TuiFrameView {
            accounts: self.accounts,
            session_id: self.session_id,
            rotated_active_id: self.rotated_active_id,
            runtime_st: self.runtime_st,
            backend_tag: tui_session_backend_tag(self.repo, self.backend),
            marked_ids: self.marked_ids,
            detail_view: self.detail_view,
            detail_scroll,
            cursor_idx: self.cursor_idx,
            scroll_offset,
            transient_notice: notice,
            pending_input: None,
            pending_confirm: None,
            home_dir: &self.repo.paths().home_dir,
            now_unix: crate::domain::clock::current_unix_seconds(),
        });
    }
}

pub(super) fn run_single_switch_in_tui(
    frame: &TuiLiveFrame<'_>,
    detail_scroll: &mut usize,
    scroll_offset: &mut usize,
    target: &crate::domain::account::AccountRecord,
    transient_status: &mut TransientStatus,
) {
    let switching_msg = format!("Switching to {}...", terminal_text(&target.email));
    frame.redraw(detail_scroll, scroll_offset, Some(&switching_msg));
    let res = OAuthClientRegistry::load(frame.repo.paths()).and_then(|registry| {
        execute_switch(
            frame.repo,
            frame.backend,
            &registry,
            &target.id,
            &SwitchOptions {
                dry_run: false,
                allow_running: false,
            },
            crate::domain::clock::current_unix_seconds(),
        )
    });
    let done_at = Instant::now();
    match res {
        Ok(out) => transient_status.set_info(format_tui_switch_status_notice(&out), done_at),
        Err(e) => transient_status.set_error(
            format!("Switch error: {}", terminal_text(&e.message)),
            done_at,
        ),
    }
}

pub(super) fn tui_session_backend_tag(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
) -> &'static str {
    if repo.paths().slot_kind.is_app() {
        "app"
    } else {
        backend.name()
    }
}

pub(super) struct TuiRefreshOpts<'a> {
    pub(super) explicit_file_backend: bool,
    pub(super) proxy_override: Option<&'a str>,
}

pub(super) struct TuiViewStateMut<'a> {
    pub(super) detail_scroll: &'a mut usize,
    pub(super) scroll_offset: &'a mut usize,
    pub(super) transient_status: &'a mut TransientStatus,
}

pub(super) async fn run_single_refresh_in_tui(
    frame: &TuiLiveFrame<'_>,
    opts: TuiRefreshOpts<'_>,
    view_state: TuiViewStateMut<'_>,
    target: &crate::domain::account::AccountRecord,
    exit_sigs: &mut ExitSignals,
) -> bool {
    let TuiRefreshOpts {
        explicit_file_backend,
        proxy_override,
    } = opts;
    let TuiViewStateMut {
        detail_scroll,
        scroll_offset,
        transient_status,
    } = view_state;
    if frame.repo.paths().slot_kind.is_app() {
        transient_status.set_info(
            "Quota refresh requires --slot cli (official agy /usage reads cli slot).".into(),
            Instant::now(),
        );
        return false;
    }
    let refreshing_msg = format!(
        "Refreshing active quota for {} via official agy...",
        terminal_text(&target.email)
    );
    frame.redraw(detail_scroll, scroll_offset, Some(&refreshing_msg));
    let now_unix = crate::domain::clock::current_unix_seconds();
    let proxy_owned = proxy_override.map(str::to_owned);
    let mut refresh_fut = std::pin::pin!(async {
        reconcile_pending_journal_before_write(frame.repo, frame.backend, now_unix)?;
        refresh_active_slot_quota_via_official_cli_with_proxy(
            frame.repo,
            frame.backend,
            explicit_file_backend,
            proxy_owned,
            Some(&target.id),
            crate::domain::clock::current_unix_seconds(),
        )
        .await
    });
    let mut interrupted_r = false;
    let mut last_size = query_live_terminal_size();
    let refresh_res = loop {
        tokio::select! {
            _ = exit_sigs.recv() => {
                interrupted_r = true;
                break None;
            }
            _ = tokio::time::sleep(Duration::from_millis(20)) => {
                let (should_exit, saw_resize) = poll_raw_tty_interrupt_or_resize();
                if should_exit {
                    interrupted_r = true;
                    break None;
                }
                let live_size = query_live_terminal_size();
                if saw_resize || live_size != last_size {
                    last_size = live_size;
                    frame.redraw(detail_scroll, scroll_offset, Some(&refreshing_msg));
                }
            }
            res = &mut refresh_fut => break Some(res),
        }
    };
    if interrupted_r {
        return true;
    }
    if let Some(res) = refresh_res {
        let done_at = Instant::now();
        match res {
            Ok(outcome) => {
                let msg = format_tui_refresh_status_notice(&outcome);
                if outcome.validation_blocked {
                    transient_status.set_error(msg, done_at);
                } else {
                    transient_status.set_info(msg, done_at);
                }
            }
            Err(e) => transient_status.set_error(
                format!("Refresh error: {}", terminal_text(&e.message)),
                done_at,
            ),
        }
    }
    false
}

pub(super) fn update_label_in_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    account_id: &str,
    email: &str,
    raw_label: &str,
    transient_status: &mut TransientStatus,
) {
    let now_unix = crate::domain::clock::current_unix_seconds();
    let res = reconcile_pending_journal_before_write(repo, backend, now_unix).and_then(|_| {
        repo.with_write_lock(|tx| tx.set_account_custom_label(account_id, Some(raw_label)))
    });
    let done_at = Instant::now();
    match res {
        Ok(updated) => {
            if let Some(ref lbl) = updated.custom_label {
                transient_status.set_info(
                    format!(
                        "Updated label for {} to \"{}\".",
                        terminal_text(email),
                        terminal_text(lbl)
                    ),
                    done_at,
                );
            } else {
                transient_status.set_info(
                    format!("Cleared label for {}.", terminal_text(email)),
                    done_at,
                );
            }
        }
        Err(e) => transient_status.set_error(
            format!("Label error: {}", terminal_text(&e.message)),
            done_at,
        ),
    }
}

pub(super) fn export_accounts_in_tui(
    repo: &StoreRepository,
    output_path: &Path,
    account_ids: &[String],
    transient_status: &mut TransientStatus,
) {
    let res = export_transfer_bundle_file(repo, output_path, true, false, account_ids);
    let done_at = Instant::now();
    match res {
        Ok(count) => transient_status.set_info(
            format!(
                "Exported {count} account(s) to {} (0600).",
                terminal_text(&output_path.to_string_lossy())
            ),
            done_at,
        ),
        Err(e) => transient_status.set_error(
            format!("Export error: {}", terminal_text(&e.message)),
            done_at,
        ),
    }
}

pub(super) fn set_accounts_disabled_in_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    target_ids: Option<&[String]>,
    is_marked_scope: bool,
    disable: bool,
    transient_status: &mut TransientStatus,
) {
    let now_unix = crate::domain::clock::current_unix_seconds();
    let reason = if is_marked_scope {
        "Disabled marked in TUI"
    } else {
        "Disabled all in TUI"
    };
    let res: CliResult<(usize, usize)> = (|| {
        reconcile_pending_journal_before_write(repo, backend, now_unix)?;
        let owned_all: Vec<String>;
        let ids: &[String] = match target_ids {
            Some(ids) => ids,
            None => {
                owned_all = repo
                    .read_snapshot()?
                    .accounts
                    .into_iter()
                    .map(|a| a.id)
                    .collect();
                &owned_all
            }
        };
        repo.with_write_lock(|tx| {
            let (mut changed, mut found) = (0usize, 0usize);
            for id in ids {
                if let Some(acc) = tx.load_account_opt(id)? {
                    found += 1;
                    if acc.disabled != disable {
                        if disable {
                            tx.mark_account_disabled(
                                id,
                                DisableReasonCode::Manual,
                                Some(reason.into()),
                                now_unix,
                            )?;
                        } else {
                            tx.mark_account_enabled(id)?;
                        }
                        changed += 1;
                    }
                }
            }
            Ok((changed, found))
        })
    })();
    let (past, lower) = if disable {
        ("Disabled", "disabled")
    } else {
        ("Enabled", "enabled")
    };
    let done_at = Instant::now();
    match (res, is_marked_scope) {
        (Ok((0, total)), true) => transient_status.set_info(
            format!("All {total} marked account(s) are already {lower}."),
            done_at,
        ),
        (Ok((changed, total)), true) => transient_status.set_info(
            format!("{past} {changed} of {total} marked account(s)."),
            done_at,
        ),
        (Ok((0, _)), false) => {
            transient_status.set_info(format!("All accounts are already {lower}."), done_at)
        }
        (Ok((n, _)), false) if !disable => {
            transient_status.set_info(format!("Enabled all {n} disabled account(s)."), done_at)
        }
        (Ok((n, _)), false) => {
            transient_status.set_info(format!("Disabled all {n} account(s)."), done_at)
        }
        (Err(e), _) => {
            transient_status.set_error(format!("Error: {}", terminal_text(&e.message)), done_at)
        }
    }
}

pub(super) fn delete_marked_accounts_in_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    account_ids: &[String],
    force_selected_id: Option<&str>,
    clear_slot_account_id: Option<&str>,
    cursor_idx: &mut usize,
    transient_status: &mut TransientStatus,
) -> Vec<String> {
    let mut deleted_ids = Vec::new();
    let mut cleared_any_slot = false;
    let mut first_error: Option<String> = None;

    for id in account_ids {
        let now_unix = crate::domain::clock::current_unix_seconds();
        let force_sel = force_selected_id == Some(id.as_str());
        let clear_slot = clear_slot_account_id == Some(id.as_str());
        match execute_account_delete(repo, backend, id, force_sel, clear_slot, now_unix) {
            Ok((_deleted, cleared_slot)) => {
                deleted_ids.push(id.clone());
                if cleared_slot {
                    cleared_any_slot = true;
                }
            }
            Err(e) => {
                first_error = Some(e.message);
                break;
            }
        }
    }

    clamp_cursor_to_repo(repo, cursor_idx);
    let done_at = Instant::now();
    if let Some(err_msg) = first_error {
        transient_status.set_error(
            format!(
                "Deleted {}/{} marked account(s); stopped on error: {}",
                deleted_ids.len(),
                account_ids.len(),
                terminal_text(&err_msg)
            ),
            done_at,
        );
    } else {
        transient_status.set_info(
            format!(
                "Deleted {} marked account(s){}.",
                deleted_ids.len(),
                slot_cleared_suffix(cleared_any_slot)
            ),
            done_at,
        );
    }
    deleted_ids
}

pub(super) fn clamp_cursor_to_repo(repo: &StoreRepository, cursor_idx: &mut usize) {
    let remaining = repo.read_snapshot().map(|s| s.accounts.len()).unwrap_or(0);
    *cursor_idx = remaining
        .checked_sub(1)
        .map_or(0, |last| (*cursor_idx).min(last));
}

pub(super) fn slot_cleared_suffix(cleared: bool) -> &'static str {
    if cleared {
        " and cleared active slot"
    } else {
        ""
    }
}

pub(super) fn delete_account_in_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    account_id: &str,
    force_selected: bool,
    clear_active_slot: bool,
    cursor_idx: &mut usize,
    transient_status: &mut TransientStatus,
) -> bool {
    let now_unix = crate::domain::clock::current_unix_seconds();
    let res = execute_account_delete(
        repo,
        backend,
        account_id,
        force_selected,
        clear_active_slot,
        now_unix,
    );
    let done_at = Instant::now();
    match res {
        Ok((deleted, cleared_slot)) => {
            clamp_cursor_to_repo(repo, cursor_idx);
            transient_status.set_info(
                format!(
                    "Deleted {}{}.",
                    terminal_text(&deleted.email),
                    slot_cleared_suffix(cleared_slot)
                ),
                done_at,
            );
            true
        }
        Err(e) => {
            transient_status.set_error(
                format!("Delete error: {}", terminal_text(&e.message)),
                done_at,
            );
            false
        }
    }
}

pub(super) fn reorder_selected_in_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    accounts: &[crate::domain::account::AccountRecord],
    cursor_idx: &mut usize,
    move_up: bool,
    transient_status: &mut TransientStatus,
) {
    if accounts.len() < 2 || *cursor_idx >= accounts.len() {
        return;
    }
    let next_idx = if move_up {
        cursor_idx.saturating_sub(1)
    } else {
        (*cursor_idx + 1).min(accounts.len() - 1)
    };
    if next_idx == *cursor_idx {
        return;
    }
    let email = accounts[*cursor_idx].email.clone();
    let mut ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
    ids.swap(*cursor_idx, next_idx);

    let now_unix = crate::domain::clock::current_unix_seconds();
    let res = reconcile_pending_journal_before_write(repo, backend, now_unix)
        .and_then(|_| repo.with_write_lock(|tx| tx.reorder_accounts(ids, now_unix)));
    let done_at = Instant::now();
    match res {
        Ok(_) => {
            *cursor_idx = next_idx;
            transient_status.set_info(
                format!("Moved {} to #{}.", terminal_text(&email), next_idx + 1),
                done_at,
            );
        }
        Err(e) => {
            transient_status.set_error(
                format!("Reorder error: {}", terminal_text(&e.message)),
                done_at,
            );
        }
    }
}

pub(super) fn format_tui_switch_status_notice(
    out: &crate::switching::executor::SwitchOutcome,
) -> String {
    let id = terminal_text(&out.target_account_id);
    let email = terminal_text(&out.target_email);
    if out.validation_blocked && out.runtime_warning.is_some() {
        format!("verify-blocked: open new agy, press r — {email} ({id})")
    } else if out.validation_blocked {
        format!("verify-blocked: open agy, press r — {email} ({id})")
    } else if out.runtime_warning.is_some() {
        format!("Switched: new agy uses this; running keeps old — {email} ({id})")
    } else {
        format!("Switched active slot to {id} ({email}).")
    }
}

pub(super) fn format_tui_refresh_status_notice(
    outcome: &crate::quota::official_cli::ActiveSlotQuotaRefreshOutcome,
) -> String {
    let id = terminal_text(&outcome.account.id);
    let email = terminal_text(&outcome.account.email);
    if outcome.validation_blocked {
        format!("verify-blocked: open agy, press r — {email} ({id})")
    } else {
        format!("Refreshed quota for {email}.")
    }
}
