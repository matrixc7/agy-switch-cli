use super::*;

#[derive(Debug, Clone)]
pub(super) enum PendingTuiConfirm {
    DeleteAccount {
        account_id: String,
        email: String,
        force_selected: bool,
        clear_active_slot: bool,
    },
    DeleteMarked {
        account_ids: Vec<String>,
        force_selected_id: Option<String>,
        clear_slot_account_id: Option<String>,
    },
    DisableAll {
        account_ids: Vec<String>,
    },
    DisableMarked {
        marked_ids: Vec<String>,
        enabled_ids: Vec<String>,
    },
    ExportBundle {
        account_ids: Vec<String>,
        all_accounts: bool,
        output_path: PathBuf,
    },
}

pub(super) fn is_index_selected(snap: &crate::store::repository::StoreSnapshot, id: &str) -> bool {
    snap.index.selected_account_id.as_deref() == Some(id)
}

pub(super) fn active_slot_owner_id(
    session_id: &crate::domain::account::SessionIdentity,
) -> Option<&str> {
    match session_id {
        crate::domain::account::SessionIdentity::Matched { account_id, .. }
        | crate::domain::account::SessionIdentity::DriftedKnown { account_id, .. } => {
            Some(account_id.as_str())
        }
        _ => None,
    }
}

pub(super) fn id_slice_matches_set(expected: &[String], actual: &HashSet<&str>) -> bool {
    !expected.is_empty()
        && expected.len() == actual.len()
        && expected.iter().all(|id| actual.contains(id.as_str()))
}

pub(super) fn export_confirm_warning_fits(cols: usize, rows: usize) -> bool {
    cols >= EXPORT_MIN_COLS && rows >= EXPORT_MIN_ROWS
}

pub(super) fn confirm_matches_live_state(
    confirm: &PendingTuiConfirm,
    snap: &crate::store::repository::StoreSnapshot,
    session_id: &crate::domain::account::SessionIdentity,
) -> bool {
    let accounts = &snap.accounts;
    if accounts.is_empty() {
        return false;
    }
    let live_slot_owner = active_slot_owner_id(session_id);
    match confirm {
        PendingTuiConfirm::DeleteAccount {
            account_id,
            email,
            force_selected,
            clear_active_slot,
        } => accounts.iter().any(|a| {
            a.id == *account_id
                && a.email == *email
                && is_index_selected(snap, &a.id) == *force_selected
                && (live_slot_owner == Some(a.id.as_str())) == *clear_active_slot
        }),
        PendingTuiConfirm::DeleteMarked {
            account_ids,
            force_selected_id,
            clear_slot_account_id,
        } => {
            let live_force = snap
                .index
                .selected_account_id
                .as_deref()
                .filter(|sid| account_ids.iter().any(|id| id == sid));
            let live_clear = live_slot_owner.filter(|aid| account_ids.iter().any(|id| id == aid));
            !account_ids.is_empty()
                && account_ids
                    .iter()
                    .all(|id| accounts.iter().any(|a| a.id == *id))
                && live_force == force_selected_id.as_deref()
                && live_clear == clear_slot_account_id.as_deref()
        }
        PendingTuiConfirm::DisableAll { account_ids } => {
            let live_enabled: HashSet<&str> = accounts
                .iter()
                .filter(|a| !a.disabled)
                .map(|a| a.id.as_str())
                .collect();
            id_slice_matches_set(account_ids, &live_enabled)
        }
        PendingTuiConfirm::DisableMarked {
            marked_ids,
            enabled_ids,
        } => {
            let live_marked_enabled: HashSet<&str> = accounts
                .iter()
                .filter(|a| !a.disabled && marked_ids.iter().any(|id| id == &a.id))
                .map(|a| a.id.as_str())
                .collect();
            !marked_ids.is_empty()
                && marked_ids
                    .iter()
                    .all(|id| accounts.iter().any(|a| a.id == *id))
                && id_slice_matches_set(enabled_ids, &live_marked_enabled)
        }
        PendingTuiConfirm::ExportBundle {
            account_ids,
            all_accounts,
            ..
        } => {
            if *all_accounts {
                let live_all: HashSet<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
                id_slice_matches_set(account_ids, &live_all)
            } else {
                !account_ids.is_empty()
                    && account_ids
                        .iter()
                        .all(|id| accounts.iter().any(|a| a.id == *id))
            }
        }
    }
}

pub(super) fn export_path_looks_like_secret(raw: &str, home_dir: &Path) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if crate::error::path_looks_like_accidental_secret(Path::new(trimmed)) {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let rest_clean = rest.trim_start_matches('/');
        if !rest_clean.is_empty()
            && crate::error::path_looks_like_accidental_secret(Path::new(rest_clean))
        {
            return true;
        }
    }
    if let Ok(expanded) = expand_tui_export_path(trimmed, home_dir) {
        if crate::error::path_looks_like_accidental_secret(&expanded) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub(super) enum PendingTuiInput {
    ExportPath {
        account_ids: Vec<String>,
        all_accounts: bool,
        scope_label: String,
        buffer: String,
    },
    EditLabel {
        account_id: String,
        email: String,
        buffer: String,
    },
}

impl PendingTuiInput {
    pub(super) fn max_chars(&self) -> usize {
        match self {
            Self::ExportPath { .. } => MAX_TUI_EXPORT_PATH_CHARS,
            Self::EditLabel { .. } => MAX_TUI_LABEL_CHARS,
        }
    }

    pub(super) fn buffer_mut(&mut self) -> &mut String {
        match self {
            Self::ExportPath { buffer, .. } | Self::EditLabel { buffer, .. } => buffer,
        }
    }

    pub(super) fn push_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        let cap = self.max_chars();
        let buf = self.buffer_mut();
        if buf.chars().count() < cap {
            buf.push(ch);
        }
    }

    pub(super) fn pop_grapheme(&mut self) {
        let buf = self.buffer_mut();
        if let Some((idx, _)) =
            UnicodeSegmentation::grapheme_indices(buf.as_str(), true).next_back()
        {
            buf.truncate(idx);
        }
    }

    pub(super) fn clear(&mut self) {
        self.buffer_mut().clear();
    }
}

pub(super) fn default_tui_export_path(cwd: &Path, now_unix: i64) -> String {
    let stamp = jiff::Timestamp::from_second(now_unix)
        .ok()
        .map(|ts| {
            ts.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y%m%d-%H%M%S")
                .to_string()
        })
        .unwrap_or_else(|| now_unix.to_string());
    let base = format!("agy-export-{stamp}");
    let first_name = format!("{base}.json");
    if std::fs::symlink_metadata(cwd.join(&first_name)).is_err() {
        return format!("./{first_name}");
    }
    for n in 2..=999 {
        let cand = format!("{base}-{n}.json");
        if std::fs::symlink_metadata(cwd.join(&cand)).is_err() {
            return format!("./{cand}");
        }
    }
    format!("./{base}-new.json")
}

pub(super) fn expand_tui_export_path(raw: &str, home_dir: &Path) -> CliResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("Export path cannot be empty."));
    }
    if trimmed == "~" {
        return Err(CliError::usage(
            "Export path must point to a file, not a directory.",
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return Err(CliError::usage(
                "Export path must point to a file, not a directory.",
            ));
        }
        return Ok(home_dir.join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

#[derive(Debug, Clone, Default)]
pub(super) struct TransientStatus {
    pub(super) message: Option<(String, Instant)>,
}

impl TransientStatus {
    pub(super) fn set_info(&mut self, msg: String, now: Instant) {
        self.message = Some((msg, now + TRANSIENT_INFO_TTL));
    }

    pub(super) fn set_error(&mut self, msg: String, now: Instant) {
        self.message = Some((msg, now + TRANSIENT_ERROR_TTL));
    }

    /// Clears the transient notice once its deadline has elapsed; returns `true` when state changed.
    pub(super) fn expire_if_due(&mut self, now: Instant) -> bool {
        if let Some((_, deadline)) = &self.message {
            if now >= *deadline {
                self.message = None;
                return true;
            }
        }
        false
    }

    pub(super) fn active_text(&self) -> Option<&str> {
        self.message.as_ref().map(|(msg, _)| msg.as_str())
    }
}

pub(super) fn resolve_tui_targets<'a>(
    accounts: &'a [crate::domain::account::AccountRecord],
    cursor_idx: usize,
    marked_ids: &HashSet<String>,
) -> (Vec<&'a crate::domain::account::AccountRecord>, bool) {
    if !marked_ids.is_empty() {
        let marked: Vec<&crate::domain::account::AccountRecord> = accounts
            .iter()
            .filter(|a| marked_ids.contains(&a.id))
            .collect();
        if !marked.is_empty() {
            return (marked, true);
        }
    }
    match accounts.get(cursor_idx) {
        Some(acc) => (vec![acc], false),
        None => (Vec::new(), false),
    }
}

pub(super) enum InputKeyOutcome {
    Continue(PendingTuiInput),
    Finished,
}

pub(super) fn apply_pending_input_key(
    mut inp: PendingTuiInput,
    key: crossterm::event::KeyEvent,
    repo: &StoreRepository,
    backend: &dyn CredentialBackend,
    pending_confirm: &mut Option<PendingTuiConfirm>,
    transient_status: &mut TransientStatus,
) -> InputKeyOutcome {
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('u' | 'U'))
    {
        inp.clear();
        return InputKeyOutcome::Continue(inp);
    }
    match key.code {
        KeyCode::Esc => {
            let msg = match inp {
                PendingTuiInput::ExportPath { .. } => "Canceled export.",
                PendingTuiInput::EditLabel { .. } => "Canceled label edit.",
            };
            transient_status.set_info(msg.into(), Instant::now());
            InputKeyOutcome::Finished
        }
        KeyCode::Backspace => {
            inp.pop_grapheme();
            InputKeyOutcome::Continue(inp)
        }
        KeyCode::Enter => {
            match inp {
                PendingTuiInput::ExportPath {
                    account_ids,
                    all_accounts,
                    buffer,
                    ..
                } => {
                    if export_path_looks_like_secret(&buffer, &repo.paths().home_dir) {
                        transient_status.set_error(
                            "Export error: Export path expects a filesystem file path, not a literal credential value (redacted)."
                                .into(),
                            Instant::now(),
                        );
                    } else {
                        match expand_tui_export_path(&buffer, &repo.paths().home_dir) {
                            Ok(output_path) => {
                                let (cols, rows) = query_live_terminal_size().unwrap_or((0, 0));
                                if !export_confirm_warning_fits(cols, rows) {
                                    transient_status.set_error(
                                        format!(
                                            "Export canceled: terminal requires >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} to display PLAINTEXT warning."
                                        ),
                                        Instant::now(),
                                    );
                                } else {
                                    *pending_confirm = Some(PendingTuiConfirm::ExportBundle {
                                        account_ids,
                                        all_accounts,
                                        output_path,
                                    });
                                }
                            }
                            Err(e) => {
                                transient_status.set_error(
                                    format!("Export error: {}", terminal_text(&e.message)),
                                    Instant::now(),
                                );
                            }
                        }
                    }
                }
                PendingTuiInput::EditLabel {
                    account_id,
                    email,
                    buffer,
                } => {
                    update_label_in_tui(
                        repo,
                        backend,
                        &account_id,
                        &email,
                        &buffer,
                        transient_status,
                    );
                }
            }
            InputKeyOutcome::Finished
        }
        KeyCode::Char(ch)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            inp.push_char(ch);
            InputKeyOutcome::Continue(inp)
        }
        _ => InputKeyOutcome::Continue(inp),
    }
}
