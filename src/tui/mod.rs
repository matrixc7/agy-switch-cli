mod actions;
mod compact;
mod detail;
mod input;
mod prompt;
mod render;
mod state;
mod table;
#[cfg(test)]
mod tests;

use crate::cli::dto::{
    extract_display_quota_groups, extract_supported_models, format_bar_and_pct_with_blocks,
    format_bucket_reset_parts, format_compact_reset_duration, format_model_groups_bullet_lines,
    format_relative_age, format_runtime_state_human, format_session_identity_human,
    format_unix_local_minute, format_window_label, group_supported_models_by_family,
    window_sort_rank, DisplayQuotaGroup,
};
use crate::cli::secret_input::{ensure_interactive_tty, ExitSignals, TermiosSignalGuard};
use crate::domain::account::DisableReasonCode;
use crate::domain::quota::{
    evaluate_account_quota, is_empty_quota_placeholder, is_unused_full_bucket_reset_time,
    observed_quota_percentage, quota_pool, QuotaEval, QuotaPool, DEFAULT_QUOTA_MAX_AGE_SECS,
};
use crate::error::{CliError, CliResult};
use crate::oauth::registry::OAuthClientRegistry;
use crate::quota::official_cli::refresh_active_slot_quota_via_official_cli_with_proxy;
use crate::session::backend::{CredentialBackend, SlotInspectState};
use crate::session::journal::reconcile_pending_journal_before_write;
use crate::session::payload::resolve_session_identity;
use crate::session::process::observe_runtime_state;
use crate::store::repository::StoreRepository;
use crate::store::transfer::export_transfer_bundle_file;
use crate::switching::executor::{
    execute_account_delete, execute_switch, slot_matches_selected_rotated_account, SwitchOptions,
};
use crate::terminal::{
    pad_right_display_width, query_stdout_winsize, terminal_display_width as display_width,
    terminal_text, truncate_display_width,
};
use actions::*;
use compact::*;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType},
};
use input::*;
use prompt::*;
use render::*;
use state::*;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use table::*;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct RawModeGuard {
    _sig_guard: Option<TermiosSignalGuard>,
}

impl RawModeGuard {
    fn enter() -> CliResult<Self> {
        ensure_interactive_tty("tui")?;
        let sig_guard = TermiosSignalGuard::try_install_sigquit_alt(libc::STDIN_FILENO);
        terminal::enable_raw_mode().map_err(|e| {
            CliError::io(
                "tui_raw_mode_failed",
                format!("Cannot enable terminal raw mode: {e}"),
            )
        })?;
        let _ = execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide);
        Ok(Self {
            _sig_guard: sig_guard,
        })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
        let _ = io::stdout().flush();
        let _ = terminal::disable_raw_mode();
    }
}

pub const TUI_KEYS_LINE_1: &str =
    "Keys   : ↑/↓ select · g/G top/end · [/] reorder · Space mark · Enter/s switch · i info · q/Esc quit";
pub const TUI_KEYS_LINE_2: &str =
    "Manage : r refresh (on *) · e/E enable · d/D disable · l label · o/O export · x delete";
pub(super) const TUI_DETAIL_KEYS_LINE_ACTIVE: &str =
    "Keys   : ←/→ account · ↑/↓ scroll · Space mark · l label · r refresh · Enter/s switch · i/Esc back · q quit";
pub(super) const TUI_DETAIL_KEYS_LINE_DORMANT: &str =
    "Keys   : ←/→ account · ↑/↓ scroll · Space mark · l label · Enter/s switch · i/Esc back · q quit";
pub(super) const TUI_DORMANT_REFRESH_HINT: &str =
    "Switch to this account first (press 's'), then press 'r' to refresh active quota.";
pub(super) const TRANSIENT_INFO_TTL: Duration = Duration::from_secs(3);
pub(super) const TRANSIENT_ERROR_TTL: Duration = Duration::from_secs(5);
pub(super) const MAX_TUI_LABEL_CHARS: usize = 64;
pub(super) const MAX_TUI_EXPORT_PATH_CHARS: usize = 512;

/// Optional interactive SSH dashboard (`#[cfg(feature = "tui")]`).
/// Strictly delegates ALL mutations to the application service layer (`execute_switch`,
/// `refresh_active_slot_quota_via_official_cli`, `repo.with_write_lock`,
/// `export_transfer_bundle_file`) and integrates OS signal streams
/// (`SIGTERM`, `SIGINT`, `SIGHUP`, `SIGQUIT`) so terminal `ECHO` and alternate screen are reliably
/// restored even on external signal termination!
#[derive(Default)]
struct TuiLoopState {
    cursor_idx: usize,
    scroll_offset: usize,
    detail_view: bool,
    detail_scroll: usize,
    marked_ids: HashSet<String>,
    transient_status: TransientStatus,
    pending_confirm: Option<PendingTuiConfirm>,
    last_frame: Option<FrameRenderMeta>,
    hidden_too_small: bool,
    pending_input: Option<PendingTuiInput>,
}

impl TuiLoopState {
    fn as_refs(&mut self) -> TuiUiRefs<'_> {
        TuiUiRefs {
            cursor_idx: &mut self.cursor_idx,
            scroll_offset: &mut self.scroll_offset,
            detail_view: &mut self.detail_view,
            detail_scroll: &mut self.detail_scroll,
            marked_ids: &mut self.marked_ids,
            transient_status: &mut self.transient_status,
            pending_confirm: &mut self.pending_confirm,
            last_frame: &mut self.last_frame,
            hidden_too_small: &mut self.hidden_too_small,
            pending_input: &mut self.pending_input,
        }
    }
}

pub async fn run_interactive_tui(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    explicit_file_backend: bool,
    proxy_override: Option<String>,
) -> CliResult<()> {
    let mut exit_sigs = ExitSignals::install();

    let _guard = RawModeGuard::enter()?;
    let mut st = TuiLoopState::default();
    let mut last_redraw = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut force_redraw = true;

    loop {
        if st.pending_input.is_none()
            && st.pending_confirm.is_none()
            && st.transient_status.expire_if_due(Instant::now())
        {
            force_redraw = true;
        }
        let polled_size = query_live_terminal_size().unwrap_or((0, 0));
        if st.last_frame.is_some_and(|f| f.size != polled_size) {
            force_redraw = true;
        }

        if force_redraw || last_redraw.elapsed() >= Duration::from_millis(250) {
            let mut ui = st.as_refs();
            if redraw_tui_frame(repo, backend, &mut ui)? {
                break;
            }
            last_redraw = Instant::now();
            force_redraw = false;
        }

        if !event::poll(Duration::ZERO)
            .map_err(|e| CliError::io("tui_poll_error", format!("TUI event poll error: {e}")))?
        {
            tokio::select! {
                _ = exit_sigs.recv() => break,
                _ = tokio::time::sleep(Duration::from_millis(20)) => continue,
            }
        }

        let ev = event::read()
            .map_err(|e| CliError::io("tui_read_error", format!("TUI event read error: {e}")))?;
        let key = match ev {
            Event::Resize(_, _) => {
                let live_size = query_live_terminal_size().unwrap_or((0, 0));
                if st
                    .last_frame
                    .is_some_and(|f| f.layout == TuiLayout::TooSmall)
                    || resolve_layout(live_size.0, live_size.1) == TuiLayout::TooSmall
                {
                    st.hidden_too_small = true;
                }
                invalidate_prompts_on_resize(
                    live_size,
                    &mut st.pending_confirm,
                    &mut st.pending_input,
                    &mut st.transient_status,
                );
                st.last_frame = None;
                force_redraw = true;
                continue;
            }
            Event::Key(k) if k.kind == KeyEventKind::Press => k,
            _ => continue,
        };

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            break;
        }

        let live_size = query_live_terminal_size().unwrap_or((0, 0));
        let live_layout = resolve_layout(live_size.0, live_size.1);
        let is_too_small_quit = (key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('d' | 'D')))
            || (!key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && key.code == KeyCode::Char('q'));

        let rendered_matches_live = st
            .last_frame
            .is_some_and(|f| f.size == live_size && f.layout != TuiLayout::TooSmall);
        if live_layout == TuiLayout::TooSmall || !rendered_matches_live {
            if st
                .last_frame
                .is_some_and(|f| f.layout == TuiLayout::TooSmall)
                || live_layout == TuiLayout::TooSmall
            {
                st.hidden_too_small = true;
            }
            if st.last_frame.is_none_or(|f| f.size != live_size) {
                invalidate_prompts_on_resize(
                    live_size,
                    &mut st.pending_confirm,
                    &mut st.pending_input,
                    &mut st.transient_status,
                );
                st.last_frame = None;
                force_redraw = true;
            }
            if live_layout == TuiLayout::TooSmall {
                st.pending_confirm = None;
                st.pending_input = None;
            }
            if is_too_small_quit {
                break;
            }
            continue;
        }
        let active_frame = st.last_frame.expect("checked rendered_matches_live");

        if let Some(inp) = st.pending_input.take() {
            force_redraw = true;
            let mut ui = st.as_refs();
            if drain_pending_input(inp, key, active_frame.size, repo, backend, &mut ui)? {
                break;
            }
            continue;
        }

        if let Some(pending) = st.pending_confirm.take() {
            force_redraw = true;
            let mut ui = st.as_refs();
            handle_pending_confirm(pending, key, active_frame, repo, backend, &mut ui);
            continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('d' | 'D'))
        {
            break;
        }

        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            continue;
        }

        let (snap, session_id, rotated_active_id, runtime_st) = load_tui_state(
            repo,
            backend,
            &mut st.marked_ids,
            &mut st.cursor_idx,
            &mut st.detail_view,
            &mut st.detail_scroll,
        )?;
        force_redraw = true;

        match key.code {
            KeyCode::Char('q') => break,
            KeyCode::Char(' ') => {
                if let Some(target) = snap.accounts.get(st.cursor_idx) {
                    if !st.marked_ids.remove(&target.id) {
                        st.marked_ids.insert(target.id.clone());
                    }
                }
                continue;
            }
            KeyCode::Char('l') => {
                if let Some(target) = snap.accounts.get(st.cursor_idx) {
                    let initial = target
                        .custom_label
                        .as_deref()
                        .map(|s| terminal_text(s).trim().to_string())
                        .unwrap_or_default();
                    st.pending_input = Some(PendingTuiInput::EditLabel {
                        account_id: target.id.clone(),
                        email: target.email.clone(),
                        buffer: initial,
                    });
                } else if !st.detail_view {
                    st.transient_status
                        .set_info("No account to label.".into(), Instant::now());
                }
                continue;
            }
            KeyCode::Enter | KeyCode::Char('s') => {
                if let Some(target) = snap.accounts.get(st.cursor_idx) {
                    let frame = TuiLiveFrame {
                        repo,
                        backend,
                        accounts: &snap.accounts,
                        session_id: &session_id,
                        rotated_active_id: rotated_active_id.as_deref(),
                        runtime_st: &runtime_st,
                        marked_ids: &st.marked_ids,
                        detail_view: st.detail_view,
                        cursor_idx: st.cursor_idx,
                    };
                    run_single_switch_in_tui(
                        &frame,
                        &mut st.detail_scroll,
                        &mut st.scroll_offset,
                        target,
                        &mut st.transient_status,
                    );
                    st.last_frame = None;
                }
                continue;
            }
            KeyCode::Char('r') => {
                let interrupted = match resolve_r_refresh_target(
                    &snap.accounts,
                    &session_id,
                    rotated_active_id.as_deref(),
                    st.cursor_idx,
                ) {
                    Ok(target) => {
                        let frame = TuiLiveFrame {
                            repo,
                            backend,
                            accounts: &snap.accounts,
                            session_id: &session_id,
                            rotated_active_id: rotated_active_id.as_deref(),
                            runtime_st: &runtime_st,
                            marked_ids: &st.marked_ids,
                            detail_view: st.detail_view,
                            cursor_idx: st.cursor_idx,
                        };
                        let res = run_single_refresh_in_tui(
                            &frame,
                            TuiRefreshOpts {
                                explicit_file_backend,
                                proxy_override: proxy_override.as_deref(),
                            },
                            TuiViewStateMut {
                                detail_scroll: &mut st.detail_scroll,
                                scroll_offset: &mut st.scroll_offset,
                                transient_status: &mut st.transient_status,
                            },
                            target,
                            &mut exit_sigs,
                        )
                        .await;
                        st.last_frame = None;
                        res
                    }
                    Err(hint) => {
                        st.transient_status
                            .set_info(hint.to_string(), Instant::now());
                        false
                    }
                };
                if interrupted {
                    break;
                }
                continue;
            }
            _ => {}
        }

        if st.detail_view {
            if !handle_detail_key(
                key.code,
                snap.accounts.len(),
                &mut st.cursor_idx,
                &mut st.detail_view,
                &mut st.detail_scroll,
            ) {
                force_redraw = false;
            }
            continue;
        }

        let mut normal_ctx = NormalKeyCtx {
            repo,
            backend,
            snap: &snap,
            session_id: &session_id,
            live_size,
            cursor_idx: &mut st.cursor_idx,
            detail_view: &mut st.detail_view,
            detail_scroll: &mut st.detail_scroll,
            marked_ids: &mut st.marked_ids,
            transient_status: &mut st.transient_status,
            pending_input: &mut st.pending_input,
            pending_confirm: &mut st.pending_confirm,
        };
        match handle_normal_key(key.code, &mut normal_ctx) {
            NormalKeyAction::Quit => break,
            NormalKeyAction::Redraw => {}
            NormalKeyAction::Noop => force_redraw = false,
        }
    }

    Ok(())
}

fn redraw_tui_frame(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    ui: &mut TuiUiRefs<'_>,
) -> CliResult<bool> {
    if ui
        .last_frame
        .is_some_and(|f| f.layout == TuiLayout::TooSmall)
    {
        *ui.hidden_too_small = true;
    }
    let live_size = query_live_terminal_size().unwrap_or((0, 0));
    let live_layout = resolve_layout(live_size.0, live_size.1);
    if ui.last_frame.is_some_and(|f| f.size != live_size) {
        invalidate_prompts_on_resize(
            live_size,
            ui.pending_confirm,
            ui.pending_input,
            ui.transient_status,
        );
    }
    if live_layout == TuiLayout::TooSmall {
        *ui.hidden_too_small = true;
        *ui.pending_confirm = None;
        *ui.pending_input = None;
    }

    let (snap, session_id, rotated_active_id, runtime_st) = load_tui_state(
        repo,
        backend,
        ui.marked_ids,
        ui.cursor_idx,
        ui.detail_view,
        ui.detail_scroll,
    )?;
    let now_unix = crate::domain::clock::current_unix_seconds();
    prune_pending_prompts(
        &snap,
        &session_id,
        live_size,
        ui.pending_input,
        ui.pending_confirm,
        ui.transient_status,
    );
    let term_cols = u16::try_from(live_size.0).unwrap_or(u16::MAX);
    let term_rows = u16::try_from(live_size.1).unwrap_or(u16::MAX);

    let render_once = |ui: &mut TuiUiRefs<'_>| -> CliResult<FrameRenderMeta> {
        let transient_with_marks = ui.transient_status.active_text().map(|msg| {
            if !ui.marked_ids.is_empty() && !msg.contains("marked") {
                format!("{msg} ({} marked)", ui.marked_ids.len())
            } else {
                msg.to_string()
            }
        });
        let (_rendered, meta) = render_dashboard_full_with_size(
            &mut TuiFrameView {
                accounts: &snap.accounts,
                session_id: &session_id,
                rotated_active_id: rotated_active_id.as_deref(),
                runtime_st: &runtime_st,
                backend_tag: tui_session_backend_tag(repo, backend),
                marked_ids: ui.marked_ids,
                detail_view: *ui.detail_view,
                detail_scroll: ui.detail_scroll,
                cursor_idx: *ui.cursor_idx,
                scroll_offset: ui.scroll_offset,
                transient_notice: transient_with_marks.as_deref(),
                pending_input: ui.pending_input.as_ref(),
                pending_confirm: ui.pending_confirm.as_ref(),
                home_dir: &repo.paths().home_dir,
                now_unix,
            },
            term_cols,
            term_rows,
        )?;
        Ok(meta)
    };

    if live_layout != TuiLayout::TooSmall && *ui.hidden_too_small && drain_hidden_period_keys() {
        return Ok(true);
    }

    let meta = match render_once(ui) {
        Ok(m) => m,
        Err(e) => {
            *ui.last_frame = None;
            return Err(e);
        }
    };
    if ui.pending_confirm.is_some() && !meta.confirm_fully_shown {
        let was_export = matches!(
            ui.pending_confirm,
            Some(PendingTuiConfirm::ExportBundle { .. })
        );
        *ui.pending_confirm = None;
        let reason = if was_export {
            format!(
                "Export canceled: terminal requires >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} to display PLAINTEXT warning."
            )
        } else {
            "Confirmation canceled: terminal too small to display full confirmation.".into()
        };
        ui.transient_status.set_error(reason, Instant::now());
        match render_once(ui) {
            Ok(fallback_meta) => {
                *ui.last_frame = Some(fallback_meta);
                *ui.hidden_too_small = fallback_meta.layout == TuiLayout::TooSmall;
            }
            Err(e) => {
                *ui.last_frame = None;
                return Err(e);
            }
        }
        return Ok(false);
    }
    *ui.last_frame = Some(meta);
    *ui.hidden_too_small = meta.layout == TuiLayout::TooSmall;
    Ok(false)
}

pub(super) fn load_tui_state(
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    marked_ids: &mut HashSet<String>,
    cursor_idx: &mut usize,
    detail_view: &mut bool,
    detail_scroll: &mut usize,
) -> CliResult<LoadedTuiState> {
    let snap = repo.read_snapshot()?;
    let slot_state = backend.inspect_slot(repo.paths());
    let session_id = resolve_session_identity(&slot_state, &snap);
    let rotated_active_id = resolve_rotated_selected_active_id(&snap, &slot_state, &session_id);
    let runtime_st = observe_runtime_state(repo.paths());
    marked_ids.retain(|id| snap.accounts.iter().any(|a| &a.id == id));
    if snap.accounts.is_empty() {
        *cursor_idx = 0;
        *detail_view = false;
        *detail_scroll = 0;
    } else if *cursor_idx >= snap.accounts.len() {
        *cursor_idx = snap.accounts.len() - 1;
        *detail_scroll = 0;
    }
    Ok((snap, session_id, rotated_active_id, runtime_st))
}

pub(super) fn resolve_rotated_selected_active_id(
    snap: &crate::store::repository::StoreSnapshot,
    slot_state: &SlotInspectState,
    session_id: &crate::domain::account::SessionIdentity,
) -> Option<String> {
    if !matches!(
        session_id,
        crate::domain::account::SessionIdentity::DriftedExternal { .. }
    ) {
        return None;
    }
    if let (SlotInspectState::Present(parsed), Some(sel_acc)) =
        (slot_state, snap.selected_account())
    {
        if slot_matches_selected_rotated_account(snap, parsed, sel_acc) {
            return Some(sel_acc.id.clone());
        }
    }
    None
}

pub(super) fn resolve_active_slot_account_id<'a>(
    session_id: &'a crate::domain::account::SessionIdentity,
    rotated_active_id: Option<&'a str>,
) -> Option<&'a str> {
    match session_id {
        crate::domain::account::SessionIdentity::Matched { account_id, .. }
        | crate::domain::account::SessionIdentity::DriftedKnown { account_id, .. } => {
            Some(account_id.as_str())
        }
        crate::domain::account::SessionIdentity::DriftedExternal { .. } => rotated_active_id,
        _ => None,
    }
}

pub(super) fn resolve_active_account<'a>(
    accounts: &'a [crate::domain::account::AccountRecord],
    session_id: &crate::domain::account::SessionIdentity,
    rotated_active_id: Option<&str>,
) -> Option<&'a crate::domain::account::AccountRecord> {
    resolve_active_slot_account_id(session_id, rotated_active_id)
        .and_then(|id| accounts.iter().find(|a| a.id == id))
}

/// Poll non-blocking raw-mode terminal events while an async refresh (`r`) is in flight.
/// Because `enable_raw_mode()` clears `ISIG`, pressing `Ctrl+C` on the keyboard delivers `0x03`
/// on `stdin` rather than an OS `SIGINT` signal. Returns `(should_exit_tui, saw_resize)`.
pub(super) fn poll_raw_tty_interrupt_or_resize() -> (bool, bool) {
    let mut saw_resize = false;
    while event::poll(Duration::ZERO).unwrap_or(false) {
        match event::read() {
            Ok(Event::Resize(_, _)) => {
                saw_resize = true;
            }
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                if (k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c' | 'C' | 'd' | 'D')))
                    || (!k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && k.code == KeyCode::Char('q'))
                    || k.code == KeyCode::Esc
                {
                    return (true, saw_resize);
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    (false, saw_resize)
}

/// Interaction T2: `r` is completely decoupled from `Space` multi-select and ONLY refreshes when
/// the cursor is on the currently active (`*`) official-slot account; pressing `r` on a dormant
/// account makes zero requests and shows a gentle status hint to switch with `s` first.
pub(super) fn resolve_r_refresh_target<'a>(
    accounts: &'a [crate::domain::account::AccountRecord],
    session_id: &crate::domain::account::SessionIdentity,
    rotated_active_id: Option<&str>,
    cursor_idx: usize,
) -> Result<&'a crate::domain::account::AccountRecord, &'static str> {
    let Some(target) = accounts.get(cursor_idx) else {
        return Err("No account selected.");
    };
    if resolve_active_slot_account_id(session_id, rotated_active_id) == Some(target.id.as_str()) {
        Ok(target)
    } else {
        Err(TUI_DORMANT_REFRESH_HINT)
    }
}

pub(super) fn query_live_terminal_size() -> Option<(usize, usize)> {
    if let Some((cols, rows)) = query_stdout_winsize() {
        return Some((usize::from(cols), usize::from(rows)));
    }
    terminal::size()
        .ok()
        .map(|(cols, rows)| (usize::from(cols), usize::from(rows)))
}

pub(super) struct TuiFrameView<'a> {
    accounts: &'a [crate::domain::account::AccountRecord],
    session_id: &'a crate::domain::account::SessionIdentity,
    rotated_active_id: Option<&'a str>,
    runtime_st: &'a crate::domain::account::RuntimeState,
    backend_tag: &'a str,
    marked_ids: &'a HashSet<String>,
    detail_view: bool,
    detail_scroll: &'a mut usize,
    cursor_idx: usize,
    scroll_offset: &'a mut usize,
    transient_notice: Option<&'a str>,
    pending_input: Option<&'a PendingTuiInput>,
    pending_confirm: Option<&'a PendingTuiConfirm>,
    home_dir: &'a Path,
    now_unix: i64,
}

fn render_dashboard_full(view: &mut TuiFrameView<'_>) -> CliResult<(String, FrameRenderMeta)> {
    let (cols, rows) = query_live_terminal_size().unwrap_or((0, 0));
    render_dashboard_full_with_size(
        view,
        u16::try_from(cols).unwrap_or(u16::MAX),
        u16::try_from(rows).unwrap_or(u16::MAX),
    )
}

fn render_dashboard_full_with_size(
    view: &mut TuiFrameView<'_>,
    term_cols: u16,
    term_rows: u16,
) -> CliResult<(String, FrameRenderMeta)> {
    let (rendered, meta) = build_dashboard_frame_with_meta(view, term_cols, term_rows);

    let mut out = io::stdout();
    execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))
        .map_err(|e| CliError::io("tui_draw_error", format!("TUI draw error: {e}")))?;
    out.write_all(rendered.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|e| CliError::io("tui_write_error", format!("TUI write error: {e}")))?;
    Ok((rendered, meta))
}
