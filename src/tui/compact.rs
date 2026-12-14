use super::detail::{
    account_state_label, build_account_detail_lines, slice_detail_lines_with_scroll,
};
use super::*;

pub(super) const MIN_TUI_COLS: usize = 60;
pub(super) const MIN_TUI_ROWS: usize = 12;
pub(super) const STD_TUI_COLS: usize = 80;
pub(super) const STD_TUI_ROWS: usize = 20;
pub(super) const EXPORT_MIN_COLS: usize = 80;
pub(super) const EXPORT_MIN_ROWS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TuiLayout {
    TooSmall,
    Compact,
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameRenderMeta {
    pub(super) size: (usize, usize),
    pub(super) layout: TuiLayout,
    pub(super) confirm_fully_shown: bool,
}

pub(super) fn resolve_layout(cols: usize, rows: usize) -> TuiLayout {
    if cols < MIN_TUI_COLS || rows < MIN_TUI_ROWS {
        TuiLayout::TooSmall
    } else if cols >= STD_TUI_COLS && rows >= STD_TUI_ROWS {
        TuiLayout::Standard
    } else {
        TuiLayout::Compact
    }
}

pub(super) fn format_too_small_line(cols: usize, rows: usize) -> String {
    if cols == 0 || rows == 0 {
        return String::new();
    }
    let msg = format!("Too small {cols}x{rows} · need {MIN_TUI_COLS}x{MIN_TUI_ROWS} · q quit");
    truncate_to_cols(&msg, cols)
}

/// Wrap text by terminal display width with hanging indentation, breaking long tokens at grapheme
/// boundaries so no character is silently dropped. Returns `None` if `max_cols` is too narrow to
/// place a single grapheme after the prefix.
pub(super) fn wrap_hanging_indent(
    first_prefix: &str,
    cont_indent: &str,
    text: &str,
    max_cols: usize,
) -> Option<Vec<String>> {
    if max_cols == 0 {
        return None;
    }
    let first_w = display_width(first_prefix);
    let cont_w = display_width(cont_indent);
    if first_w >= max_cols || cont_w >= max_cols {
        return None;
    }
    let clean = terminal_text(text);
    if clean.is_empty() {
        return Some(vec![first_prefix.to_string()]);
    }
    if display_width(&clean) <= max_cols - first_w {
        return Some(vec![format!("{first_prefix}{clean}")]);
    }
    let mut out: Vec<String> = Vec::new();
    let mut is_first = true;
    let mut cur_budget = max_cols - first_w;
    let mut cur_body = String::new();
    let mut cur_w = 0usize;

    let push_cur = |out: &mut Vec<String>,
                    is_first: &mut bool,
                    cur_budget: &mut usize,
                    cur_body: &mut String,
                    cur_w: &mut usize| {
        let pfx = if *is_first { first_prefix } else { cont_indent };
        out.push(format!("{pfx}{}", std::mem::take(cur_body)));
        *cur_w = 0;
        *is_first = false;
        *cur_budget = max_cols - cont_w;
    };

    for word in clean.split_whitespace() {
        let word_w = display_width(word);
        if !cur_body.is_empty() && cur_w + 1 + word_w <= cur_budget {
            cur_body.push(' ');
            cur_body.push_str(word);
            cur_w += 1 + word_w;
            continue;
        }
        if !cur_body.is_empty() {
            push_cur(
                &mut out,
                &mut is_first,
                &mut cur_budget,
                &mut cur_body,
                &mut cur_w,
            );
        }
        if word_w <= cur_budget {
            cur_body.push_str(word);
            cur_w = word_w;
            continue;
        }
        for g in UnicodeSegmentation::graphemes(word, true) {
            let gw = display_width(g);
            if gw > cur_budget {
                return None;
            }
            if cur_w + gw > cur_budget {
                push_cur(
                    &mut out,
                    &mut is_first,
                    &mut cur_budget,
                    &mut cur_body,
                    &mut cur_w,
                );
                if gw > cur_budget {
                    return None;
                }
            }
            cur_body.push_str(g);
            cur_w += gw;
        }
    }
    if !cur_body.is_empty() || out.is_empty() {
        let pfx = if is_first { first_prefix } else { cont_indent };
        out.push(format!("{pfx}{cur_body}"));
    }
    Some(out)
}

/// Wrap a literal value (such as a filesystem path) strictly by grapheme display width
/// without collapsing, trimming, or dropping any whitespace.
pub(super) fn wrap_literal_with_prefix(
    first_prefix: &str,
    cont_prefix: &str,
    literal: &str,
    max_cols: usize,
) -> Option<Vec<String>> {
    let first_w = display_width(first_prefix);
    let cont_w = display_width(cont_prefix);
    if max_cols == 0 || first_w >= max_cols || cont_w >= max_cols {
        return None;
    }
    let mut out = Vec::new();
    let mut is_first = true;
    let mut budget = max_cols - first_w;
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for g in UnicodeSegmentation::graphemes(literal, true) {
        let gw = display_width(g);
        if cur_w + gw > budget {
            if cur.is_empty() {
                return None;
            }
            let pfx = if is_first { first_prefix } else { cont_prefix };
            out.push(format!("{pfx}{}", std::mem::take(&mut cur)));
            is_first = false;
            budget = max_cols - cont_w;
            cur_w = 0;
        }
        if gw > budget {
            return None;
        }
        cur.push_str(g);
        cur_w += gw;
    }
    let pfx = if is_first { first_prefix } else { cont_prefix };
    out.push(format!("{pfx}{cur}"));
    Some(out)
}

/// Keep the trailing edge of an editable text buffer (plus cursor `_`) visible within `max_cols`.
pub(super) fn tail_with_cursor(value: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let clean = terminal_text(value);
    let with_cursor = format!("{clean}_");
    if display_width(&with_cursor) <= max_cols {
        return with_cursor;
    }
    if max_cols == 1 {
        return "_".into();
    }
    // Reserve 1 column for leading `…` and 1 column for trailing `_`.
    let body_budget = max_cols.saturating_sub(2);
    let mut rev_chunks: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for g in UnicodeSegmentation::graphemes(clean.as_str(), true).rev() {
        let gw = display_width(g);
        if used + gw > body_budget {
            break;
        }
        rev_chunks.push(g);
        used += gw;
    }
    rev_chunks.reverse();
    format!("…{}_", rev_chunks.concat())
}

pub(super) struct PromptFooter {
    pub(super) lines: Vec<String>,
    pub(super) confirm_fully_shown: bool,
}

pub(super) fn build_confirm_footer(
    confirm: &PendingTuiConfirm,
    cols: usize,
    total_rows: usize,
    max_rows: usize,
) -> PromptFooter {
    if cols == 0 || max_rows == 0 {
        return PromptFooter {
            lines: Vec::new(),
            confirm_fully_shown: false,
        };
    }
    if matches!(confirm, PendingTuiConfirm::ExportBundle { .. })
        && !export_confirm_warning_fits(cols, total_rows)
    {
        return PromptFooter {
            lines: vec![truncate_to_cols(
                &format!(
                    "Status: Export requires terminal >= {EXPORT_MIN_COLS}x{EXPORT_MIN_ROWS} to display PLAINTEXT warning."
                ),
                cols,
            )],
            confirm_fully_shown: false,
        };
    }

    let mut lines: Vec<String> = Vec::new();
    let push_prose = |lines: &mut Vec<String>, chunk: &str| -> bool {
        let Some(wrapped) = wrap_hanging_indent("", "  ", chunk, cols) else {
            return false;
        };
        lines.extend(wrapped);
        true
    };
    let ok = match confirm {
        PendingTuiConfirm::DeleteAccount {
            email,
            clear_active_slot: true,
            ..
        } => {
            push_prose(&mut lines, &format!("Delete {}", terminal_text(email)))
                && push_prose(&mut lines, "Also clear active agy slot? [y/N]")
        }
        PendingTuiConfirm::DeleteAccount { email, .. } => {
            let single = format!("Delete {}? [y/N]", terminal_text(email));
            if display_width(&single) <= cols {
                lines.push(single);
                true
            } else {
                push_prose(&mut lines, &format!("Delete {}", terminal_text(email)))
                    && push_prose(&mut lines, "Confirm delete? [y/N]")
            }
        }
        PendingTuiConfirm::DeleteMarked {
            account_ids,
            clear_slot_account_id: Some(_),
            ..
        } => {
            push_prose(
                &mut lines,
                &format!("Delete {} marked account(s)", account_ids.len()),
            ) && push_prose(&mut lines, "Also clear active agy slot? [y/N]")
        }
        PendingTuiConfirm::DeleteMarked { account_ids, .. } => push_prose(
            &mut lines,
            &format!("Delete {} marked account(s)? [y/N]", account_ids.len()),
        ),
        PendingTuiConfirm::DisableAll { account_ids } => push_prose(
            &mut lines,
            &format!("Disable all {} account(s)? [y/N]", account_ids.len()),
        ),
        PendingTuiConfirm::DisableMarked { enabled_ids, .. } => push_prose(
            &mut lines,
            &format!("Disable {} marked account(s)? [y/N]", enabled_ids.len()),
        ),
        PendingTuiConfirm::ExportBundle {
            account_ids,
            output_path,
            ..
        } => {
            let safe_path = if crate::error::path_looks_like_accidental_secret(output_path) {
                "[REDACTED]".to_string()
            } else {
                terminal_text(&output_path.to_string_lossy())
            };
            let single = format!(
                "PLAINTEXT tokens [y/N]: export {} to {} (0600)",
                account_ids.len(),
                safe_path
            );
            if display_width(&single) <= cols {
                lines.push(single);
                true
            } else if push_prose(
                &mut lines,
                &format!(
                    "PLAINTEXT tokens [y/N]: export {} account(s) (0600)",
                    account_ids.len()
                ),
            ) {
                if let Some(wrapped_path) =
                    wrap_literal_with_prefix("To: ", "  > ", &safe_path, cols)
                {
                    lines.extend(wrapped_path);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        }
    };

    if !ok
        || lines.is_empty()
        || lines.len() > max_rows
        || lines.iter().any(|l| display_width(l) > cols)
    {
        return PromptFooter {
            lines: vec![truncate_to_cols(
                "Status: Terminal too small to display full confirmation.",
                cols,
            )],
            confirm_fully_shown: false,
        };
    }

    PromptFooter {
        lines,
        confirm_fully_shown: true,
    }
}

pub(super) fn build_input_footer(
    input: &PendingTuiInput,
    home_dir: &Path,
    cols: usize,
    max_rows: usize,
) -> Vec<String> {
    if cols == 0 || max_rows == 0 {
        return Vec::new();
    }
    let (header, value_line) = match input {
        PendingTuiInput::ExportPath {
            scope_label,
            buffer,
            ..
        } => {
            let hdr = format!(
                "Export {} path (Enter confirm · Ctrl+U clear · Esc cancel)",
                terminal_text(scope_label)
            );
            let val = if export_path_looks_like_secret(buffer, home_dir) {
                "> [REDACTED]_".to_string()
            } else {
                format!("> {}", tail_with_cursor(buffer, cols.saturating_sub(2)))
            };
            (hdr, val)
        }
        PendingTuiInput::EditLabel { email, buffer, .. } => {
            let hdr = format!(
                "Label for {} (empty clears · Enter/Esc · Ctrl+U clear)",
                terminal_text(email)
            );
            let val = format!("> {}", tail_with_cursor(buffer, cols.saturating_sub(2)));
            (hdr, val)
        }
    };
    if max_rows == 1 {
        return vec![truncate_to_cols(&value_line, cols)];
    }
    vec![
        truncate_to_cols(&header, cols),
        truncate_to_cols(&value_line, cols),
    ]
}

pub(super) fn format_compact_runtime_tag(rt: &crate::domain::account::RuntimeState) -> String {
    match rt {
        crate::domain::account::RuntimeState::Idle => "idle".into(),
        crate::domain::account::RuntimeState::ManagedRunning { count, .. } => {
            format!("run({count})")
        }
        crate::domain::account::RuntimeState::UnmanagedRunning { pids, .. } => {
            format!("unmanaged({})", pids.len())
        }
        crate::domain::account::RuntimeState::Unverified { .. } => "rt:unverified".into(),
    }
}

pub(super) fn format_compact_session_header(
    backend_tag: &str,
    session_id: &crate::domain::account::SessionIdentity,
    runtime_st: &crate::domain::account::RuntimeState,
    cur: usize,
    total: usize,
    cols: usize,
) -> String {
    let rt_tag = format_compact_runtime_tag(runtime_st);
    let pos_tag = if total == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{total}", cur + 1)
    };
    let suffix = format!(" · {rt_tag} · {pos_tag}");
    let (prefix_kw, mid_opt) = match session_id {
        crate::domain::account::SessionIdentity::Matched { email, .. } => {
            ("matched", Some(terminal_text(email)))
        }
        crate::domain::account::SessionIdentity::DriftedKnown { email, .. } => {
            ("drifted", Some(terminal_text(email)))
        }
        crate::domain::account::SessionIdentity::DriftedExternal { email_hint, .. } => (
            "external",
            Some(
                email_hint
                    .as_deref()
                    .map(terminal_text)
                    .unwrap_or_else(|| "unknown".into()),
            ),
        ),
        crate::domain::account::SessionIdentity::Uninitialized => ("uninitialized", None),
        crate::domain::account::SessionIdentity::Corrupt { detail } => {
            ("corrupt", Some(terminal_text(detail)))
        }
        crate::domain::account::SessionIdentity::Unverified { detail } => {
            ("unverified", Some(terminal_text(detail)))
        }
    };

    let head = format!("[{backend_tag}] {prefix_kw}");
    let Some(mid) = mid_opt else {
        return truncate_to_cols(&format!("{head}{suffix}"), cols);
    };
    let fixed_w = display_width(&head) + 1 + display_width(&suffix);
    if fixed_w >= cols {
        return truncate_to_cols(&format!("{head}{suffix}"), cols);
    }
    let mid_budget = cols - fixed_w;
    let clipped_mid = truncate_to_cols(&mid, mid_budget);
    format!("{head} {clipped_mid}{suffix}")
}

pub(super) fn build_compact_quota_lines(
    quota_hdr: &ActiveQuotaHeader,
    cols: usize,
) -> (Vec<String>, Option<String>) {
    if quota_hdr.pools.is_empty() {
        let placeholder = quota_hdr
            .expanded_lines
            .first()
            .map(String::as_str)
            .unwrap_or("—");
        return (
            vec![truncate_to_cols(&format!("Quota: {placeholder}"), cols)],
            None,
        );
    }
    let (max_5h_w, max_wk_w) = pool_reset_col_widths(&quota_hdr.pools);
    let has_any_5h = quota_hdr.pools.iter().any(|p| p.short_5h.is_some());
    // Width of `5h 100% ` (8) + max_5h_w (includes parentheses).
    let col_5h_w = if has_any_5h { 8 + max_5h_w } else { 0 };
    let mut lines = Vec::with_capacity(quota_hdr.pools.len());
    for p in &quota_hdr.pools {
        let part_5h = match &p.short_5h {
            Some((pct, rst)) => {
                let tag = format!("({rst})");
                let pad = max_5h_w.saturating_sub(display_width(&tag));
                format!(
                    "5h {} {}{tag}",
                    format_pct_padded(Some(*pct)),
                    " ".repeat(pad)
                )
            }
            None if has_any_5h => " ".repeat(col_5h_w),
            None => String::new(),
        };
        let part_wk = match &p.weekly {
            Some((pct, rst)) => {
                let tag = format!("({rst})");
                let pad = max_wk_w.saturating_sub(display_width(&tag));
                format!(
                    "Wk {} {}{tag}",
                    format_pct_padded(Some(*pct)),
                    " ".repeat(pad)
                )
            }
            None => String::new(),
        };
        let body = match (part_5h.is_empty(), part_wk.is_empty()) {
            (false, false) => format!("{part_5h}   {part_wk}"),
            (false, true) => part_5h.trim_end().to_string(),
            (true, false) => part_wk,
            (true, true) => continue,
        };
        let raw = format!("{:<10}   {body}", p.name);
        lines.push(truncate_to_cols(&raw, cols));
    }
    let age_hint = quota_hdr
        .label
        .strip_prefix("Quota (")
        .and_then(|s| s.strip_suffix(')'))
        .map(|age| format!("Quota updated {age}"));
    (lines, age_hint)
}

pub(super) fn format_compact_last_used_cell(
    acc: &crate::domain::account::AccountRecord,
    is_active: bool,
    now_unix: i64,
) -> String {
    if is_active {
        return "active".into();
    }
    if let Some(out_at) = acc.last_switched_out_at.filter(|&ts| ts > 0) {
        if let Some(in_at) = acc.last_switched_in_at.filter(|&ts| ts > out_at) {
            return format_last_used_age(acc.last_used.max(in_at), now_unix);
        }
        return format_last_used_age(out_at, now_unix);
    }
    if let Some(in_at) = acc.last_switched_in_at.filter(|&ts| ts > 0) {
        return format_last_used_age(acc.last_used.max(in_at), now_unix);
    }
    if acc.last_used > 0 {
        return format_last_used_age(acc.last_used, now_unix);
    }
    "never".into()
}

pub(super) fn compute_compact_viewport(
    total: usize,
    cur: usize,
    prev_offset: usize,
    visible_rows: usize,
) -> (usize, usize) {
    if total == 0 || visible_rows == 0 {
        return (0, 0);
    }
    let cur = cur.min(total - 1);
    if total <= visible_rows {
        return (0, total);
    }
    let max_start = total - visible_rows;
    let mut start = prev_offset.min(max_start);
    if cur < start {
        start = cur;
    } else if cur >= start + visible_rows {
        start = cur + 1 - visible_rows;
    }
    start = start.min(max_start);
    (start, start + visible_rows)
}

pub(super) fn compose_compact_status_line(
    left: &str,
    right_hint: Option<&str>,
    cols: usize,
) -> String {
    let left_w = display_width(left);
    if let Some(hint) = right_hint {
        let hint_w = display_width(hint);
        if left_w + 2 + hint_w <= cols {
            let gap = cols - left_w - hint_w;
            return format!("{left}{}{hint}", " ".repeat(gap));
        }
    }
    truncate_to_cols(left, cols)
}

pub(super) fn compact_keys_line(cols: usize) -> String {
    pick_wide_or_compact(
        cols,
        "↑↓ select · Enter/s switch · i info · Space mark · r ref(*) · l lbl · d dis · x del · q quit",
        "↑↓ select   Enter switch   i info   Space mark   q quit",
    )
}

pub(super) fn compact_detail_keys_line(cols: usize, is_active: bool) -> String {
    let (wide, narrow) = if is_active {
        (
            "←/→ account · ↑/↓ scroll · Space mark · l label · r refresh · s switch · i/Esc back · q quit",
            "←/→ acct · ↑/↓ scroll · r ref · s sw · i/Esc back",
        )
    } else {
        (
            "←/→ account · ↑/↓ scroll · Space mark · l label · s switch · i/Esc back · q quit",
            "←/→ acct · ↑/↓ scroll · Space mark · s sw · i/Esc back",
        )
    };
    pick_wide_or_compact(cols, wide, narrow)
}

pub(super) fn render_compact_dashboard(
    view: &mut TuiFrameView<'_>,
    clean_backend_tag: &str,
    active_slot_id: Option<&str>,
    quota_hdr: &ActiveQuotaHeader,
    cur: usize,
    cols: usize,
    rows: usize,
) -> (String, FrameRenderMeta) {
    let marked_count = view
        .accounts
        .iter()
        .filter(|a| view.marked_ids.contains(&a.id))
        .count();

    if view.detail_view && !view.accounts.is_empty() {
        return render_compact_detail(view, clean_backend_tag, active_slot_id, cur, cols, rows);
    }

    let header_line = format_compact_session_header(
        clean_backend_tag,
        view.session_id,
        view.runtime_st,
        cur,
        view.accounts.len(),
        cols,
    );
    let (quota_lines, quota_age_hint) = build_compact_quota_lines(quota_hdr, cols);

    let (bottom_lines, confirm_fully_shown) = build_compact_bottom_lines(
        view,
        marked_count,
        quota_age_hint.as_deref(),
        cols,
        rows,
        rows.saturating_sub(1),
    );

    // Reserve header + bottom first; shrink quota lines only if confirmation needs the rows.
    let mut top_lines: Vec<String> = Vec::with_capacity(1 + quota_lines.len());
    top_lines.push(header_line);
    let budget_after_head_and_bottom = rows.saturating_sub(1 + bottom_lines.len());
    if quota_lines.len() <= budget_after_head_and_bottom {
        top_lines.extend(quota_lines);
    }

    let avail_list_rows = rows.saturating_sub(top_lines.len() + bottom_lines.len());
    let mut list_lines: Vec<String> = Vec::new();
    if view.accounts.is_empty() {
        *view.scroll_offset = 0;
        if avail_list_rows >= 2 {
            list_lines.push(truncate_to_cols("Sel   #  Email", cols));
            list_lines.push(truncate_to_cols("(no accounts)", cols));
        } else if avail_list_rows == 1 {
            list_lines.push(truncate_to_cols("(no accounts)", cols));
        }
    } else if avail_list_rows >= 2 {
        let data_cap = avail_list_rows - 1;
        let (start, end) =
            compute_compact_viewport(view.accounts.len(), cur, *view.scroll_offset, data_cap);
        *view.scroll_offset = start;
        list_lines = render_compact_account_rows(view, active_slot_id, cur, start, end, cols);
    } else if avail_list_rows == 1 {
        let (start, end) =
            compute_compact_viewport(view.accounts.len(), cur, *view.scroll_offset, 1);
        *view.scroll_offset = start;
        let rows_with_hdr =
            render_compact_account_rows(view, active_slot_id, cur, start, end, cols);
        if let Some(row) = rows_with_hdr.into_iter().nth(1) {
            list_lines.push(row);
        }
    }

    let mut frame_lines = Vec::with_capacity(rows);
    frame_lines.extend(top_lines);
    frame_lines.extend(list_lines);
    frame_lines.extend(bottom_lines);
    frame_lines.truncate(rows);

    let meta = FrameRenderMeta {
        size: (cols, rows),
        layout: TuiLayout::Compact,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}

fn build_compact_bottom_lines(
    view: &TuiFrameView<'_>,
    marked_count: usize,
    quota_age_hint: Option<&str>,
    cols: usize,
    total_rows: usize,
    max_prompt_rows: usize,
) -> (Vec<String>, bool) {
    if let Some(inp) = view.pending_input {
        return (
            build_input_footer(inp, view.home_dir, cols, max_prompt_rows.min(2)),
            false,
        );
    }
    if let Some(confirm) = view.pending_confirm {
        let prompt = build_confirm_footer(confirm, cols, total_rows, max_prompt_rows);
        return (prompt.lines, prompt.confirm_fully_shown);
    }
    let keys = compact_keys_line(cols);
    let status = match view.transient_notice {
        Some(msg) if !msg.is_empty() => {
            truncate_to_cols(&format!("Status: {}", terminal_text(msg)), cols)
        }
        _ if marked_count > 0 => compose_compact_status_line(
            &format!("Status: {marked_count} marked · Esc clear"),
            quota_age_hint,
            cols,
        ),
        _ => match quota_age_hint {
            Some(hint) => compose_compact_status_line("Status: ready", Some(hint), cols),
            None => truncate_to_cols("Status: ready", cols),
        },
    };
    (vec![keys, status], false)
}

fn render_compact_account_rows(
    view: &TuiFrameView<'_>,
    active_slot_id: Option<&str>,
    cur: usize,
    start: usize,
    end: usize,
    cols: usize,
) -> Vec<String> {
    let idx_w = view.accounts.len().max(1).to_string().len().max(2);
    // `Sel` (3) + ` ` (1) + `#` (idx_w) + `  ` (2)
    let prefix_w = 3 + 1 + idx_w + 2;
    let state_w = view.accounts[start..end]
        .iter()
        .map(|a| {
            display_width(account_state_label(
                a.disabled,
                a.is_validation_blocked_at(view.now_unix),
            ))
        })
        .max()
        .unwrap_or(5)
        .clamp(5, 14);

    let use_wide_cells = cols >= STD_TUI_COLS;
    let last_cells: Vec<String> = view.accounts[start..end]
        .iter()
        .map(|acc| {
            let is_active = active_slot_id == Some(acc.id.as_str());
            if use_wide_cells {
                format_last_used_cell(acc, is_active, view.now_unix)
            } else {
                format_compact_last_used_cell(acc, is_active, view.now_unix)
            }
        })
        .collect();
    let last_hdr = if use_wide_cells { "Last Used" } else { "Last" };
    let natural_last_w = last_cells
        .iter()
        .map(|s| display_width(s))
        .max()
        .unwrap_or(display_width(last_hdr))
        .max(display_width(last_hdr))
        .min(if use_wide_cells { 18 } else { 8 });

    // Decide whether to show Last column based on remaining Email budget (>= 18 cols).
    let with_last_overhead = prefix_w + 2 + natural_last_w + 2 + state_w;
    let (show_last, last_w, email_w) = if cols >= with_last_overhead + 18 {
        (true, natural_last_w, cols - with_last_overhead)
    } else {
        let without_last_overhead = prefix_w + 2 + state_w;
        (false, 0, cols.saturating_sub(without_last_overhead).max(8))
    };

    let mut out = Vec::with_capacity((end - start) + 1);
    let hdr_idx = format!("{:>idx_w$}", "#");
    let hdr = if show_last {
        format!(
            "Sel {hdr_idx}  {}  {}  {}",
            pad_right_display_width("Email", email_w),
            pad_right_display_width(last_hdr, last_w),
            pad_right_display_width("State", state_w),
        )
    } else {
        format!(
            "Sel {hdr_idx}  {}  {}",
            pad_right_display_width("Email", email_w),
            pad_right_display_width("State", state_w),
        )
    };
    out.push(truncate_to_cols(hdr.trim_end(), cols));

    for (rel_idx, acc) in view.accounts[start..end].iter().enumerate() {
        let idx = start + rel_idx;
        let is_active = active_slot_id == Some(acc.id.as_str());
        let marker = format_row_marker(idx == cur, is_active, view.marked_ids.contains(&acc.id));
        let num = format!("{:>idx_w$}", idx + 1);
        let raw_email = if use_wide_cells {
            format_account_email_with_label(acc)
        } else {
            terminal_text(&acc.email)
        };
        let email_cell = truncate_to_cols(&raw_email, email_w);
        let state = account_state_label(acc.disabled, acc.is_validation_blocked_at(view.now_unix));
        let line = if show_last {
            let last_cell = truncate_to_cols(&last_cells[rel_idx], last_w);
            format!(
                "{marker} {num}  {}  {}  {state}",
                pad_right_display_width(&email_cell, email_w),
                pad_right_display_width(&last_cell, last_w),
            )
        } else {
            format!(
                "{marker} {num}  {}  {state}",
                pad_right_display_width(&email_cell, email_w),
            )
        };
        out.push(truncate_to_cols(&line, cols));
    }
    out
}

fn render_compact_detail(
    view: &mut TuiFrameView<'_>,
    clean_backend_tag: &str,
    active_slot_id: Option<&str>,
    cur: usize,
    cols: usize,
    rows: usize,
) -> (String, FrameRenderMeta) {
    let acc = &view.accounts[cur];
    let is_sel = active_slot_id == Some(acc.id.as_str());
    let is_marked = view.marked_ids.contains(&acc.id);
    let (bottom_lines, confirm_fully_shown) = if let Some(inp) = view.pending_input {
        (
            build_input_footer(inp, view.home_dir, cols, rows.saturating_sub(1).min(2)),
            false,
        )
    } else if let Some(confirm) = view.pending_confirm {
        let prompt = build_confirm_footer(confirm, cols, rows, rows.saturating_sub(1));
        (prompt.lines, prompt.confirm_fully_shown)
    } else {
        let keys = compact_detail_keys_line(cols, is_sel);
        let status = view
            .transient_notice
            .filter(|m| !m.is_empty())
            .map(|msg| truncate_to_cols(&format!("Status: {}", terminal_text(msg)), cols));
        let mut bl = vec![keys];
        if let Some(st) = status {
            bl.push(st);
        }
        (bl, false)
    };

    let body_rows = rows.saturating_sub(1 + bottom_lines.len());
    let logical = build_account_detail_lines(acc, is_sel, is_marked, view.now_unix, cols);
    let slice = slice_detail_lines_with_scroll(&logical, view.detail_scroll, body_rows);
    let total_lines = logical.len();
    let range_tag = if slice.visible.is_empty() {
        format!("0/{total_lines}")
    } else {
        format!(
            "{}-{}/{total_lines}",
            slice.above + 1,
            slice.above + slice.visible.len()
        )
    };
    let mut badges = String::new();
    if is_sel {
        badges.push_str(" [*]");
    }
    if is_marked {
        badges.push_str(" [+]");
    }
    let header = truncate_to_cols(
        &format!(
            "[{clean_backend_tag}] Detail {}/{}{badges} · {range_tag}",
            cur + 1,
            view.accounts.len()
        ),
        cols,
    );

    let mut frame_lines = Vec::with_capacity(rows);
    frame_lines.push(header);
    for line in slice.visible {
        frame_lines.push(truncate_to_cols(line, cols));
    }
    frame_lines.extend(bottom_lines);
    frame_lines.truncate(rows);

    let meta = FrameRenderMeta {
        size: (cols, rows),
        layout: TuiLayout::Compact,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}
