use super::detail::{
    account_state_label, build_account_detail_lines, render_detail_card_lines,
    slice_detail_lines_with_scroll,
};
use super::*;

pub(super) const MIN_TUI_COLS: usize = 48;
pub(super) const MIN_TUI_ROWS: usize = 12;
pub(super) const BORDERED_COMPACT_TUI_COLS: usize = 60;
pub(super) const BORDERED_COMPACT_TUI_ROWS: usize = 16;
pub(super) const STD_TUI_COLS: usize = 80;
pub(super) const STD_TUI_ROWS: usize = 20;
pub(super) const EXPORT_MIN_COLS: usize = 80;
pub(super) const EXPORT_MIN_ROWS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TuiLayout {
    TooSmall,
    CompactBorderless,
    CompactBordered,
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
    } else if cols >= BORDERED_COMPACT_TUI_COLS && rows >= BORDERED_COMPACT_TUI_ROWS {
        TuiLayout::CompactBordered
    } else {
        TuiLayout::CompactBorderless
    }
}

pub(super) fn format_too_small_line(cols: usize, rows: usize) -> String {
    if cols == 0 || rows == 0 {
        return String::new();
    }
    let msg = format!("Too small {cols}x{rows} · need {MIN_TUI_COLS}x{MIN_TUI_ROWS} · q quit");
    truncate_to_cols(&msg, cols)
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
    let tight = cols < BORDERED_COMPACT_TUI_COLS;
    let (max_5h_w, max_wk_w) = pool_reset_col_widths(&quota_hdr.pools);
    let has_any_5h = quota_hdr.pools.iter().any(|p| p.short_5h.is_some());
    let inner_sep = if tight { "" } else { " " };
    let mid_sep = if tight { " " } else { "   " };
    let lead_sep = if tight { " " } else { "   " };
    let col_5h_w = if has_any_5h {
        7 + inner_sep.len() + max_5h_w
    } else {
        0
    };

    let mut lines = Vec::with_capacity(quota_hdr.pools.len());
    for p in &quota_hdr.pools {
        let part_5h = match &p.short_5h {
            Some((pct, rst)) => {
                let tag = format!("({rst})");
                let pad = max_5h_w.saturating_sub(display_width(&tag));
                format!(
                    "5h {}{inner_sep}{}{tag}",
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
                    "Wk {}{inner_sep}{}{tag}",
                    format_pct_padded(Some(*pct)),
                    " ".repeat(pad)
                )
            }
            None => String::new(),
        };
        let body = match (part_5h.is_empty(), part_wk.is_empty()) {
            (false, false) => format!("{part_5h}{mid_sep}{part_wk}"),
            (false, true) => part_5h.trim_end().to_string(),
            (true, false) => part_wk,
            (true, true) => continue,
        };
        let raw = format!("{:<10}{lead_sep}{body}", p.name);
        lines.push(truncate_to_cols(&raw, cols));
    }
    let age_hint = quota_hdr
        .label
        .strip_prefix("Quota (")
        .and_then(|s| s.strip_suffix(')'))
        .map(|age| format!("Quota updated {age}"));
    (lines, age_hint)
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
    let full = "↑↓ select · Enter/s switch · i info · Space mark · r ref(*) · l lbl · d dis · x del · q quit";
    let medium = "↑↓ select   Enter switch   i info   Space mark   q quit";
    let narrow = "↑↓ Enter sw · i info · Space mark · q quit";
    let chosen = if cols >= display_width(full) {
        full
    } else if cols >= display_width(medium) {
        medium
    } else {
        narrow
    };
    truncate_to_cols(chosen, cols)
}

pub(super) fn compact_detail_keys_line(cols: usize, is_active: bool) -> String {
    let (wide, medium, narrow) = if is_active {
        (
            "←/→ account · ↑/↓ scroll · Space mark · l label · r refresh · s switch · i/Esc back · q quit",
            "←/→ acct · ↑/↓ scroll · r ref · s sw · i/Esc back",
            "←/→ · ↑/↓ · r ref · s sw · Esc · q",
        )
    } else {
        (
            "←/→ account · ↑/↓ scroll · Space mark · l label · s switch · i/Esc back · q quit",
            "←/→ acct · ↑/↓ scroll · Space · s sw · i/Esc back",
            "←/→ · ↑/↓ · Space · s sw · Esc · q",
        )
    };
    let chosen = if cols >= display_width(wide) {
        wide
    } else if cols >= display_width(medium) {
        medium
    } else {
        narrow
    };
    truncate_to_cols(chosen, cols)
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
            let clean = terminal_text(msg);
            let full = format!("Status: {clean}");
            if marked_count > 0 && display_width(&full) > cols {
                let mark_tag = format!(" ({marked_count} marked)");
                let body = clean.strip_suffix(&mark_tag).unwrap_or(&clean);
                let budget = cols.saturating_sub(8 + display_width(&mark_tag));
                if budget >= 8 {
                    format!("Status: {}{mark_tag}", truncate_to_cols(body, budget))
                } else {
                    truncate_to_cols(&full, cols)
                }
            } else {
                truncate_to_cols(&full, cols)
            }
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

fn build_compact_detail_bottom_lines(
    view: &TuiFrameView<'_>,
    is_sel: bool,
    cols: usize,
    rows: usize,
) -> (Vec<String>, bool) {
    if let Some(inp) = view.pending_input {
        return (
            build_input_footer(inp, view.home_dir, cols, rows.saturating_sub(1).min(2)),
            false,
        );
    }
    if let Some(confirm) = view.pending_confirm {
        let prompt = build_confirm_footer(confirm, cols, rows, rows.saturating_sub(1));
        return (prompt.lines, prompt.confirm_fully_shown);
    }
    let keys = compact_detail_keys_line(cols, is_sel);
    let mut bl = vec![keys];
    if let Some(msg) = view.transient_notice.filter(|m| !m.is_empty()) {
        bl.push(truncate_to_cols(
            &format!("Status: {}", terminal_text(msg)),
            cols,
        ));
    }
    (bl, false)
}

fn build_compact_top_and_bottom(
    view: &TuiFrameView<'_>,
    clean_backend_tag: &str,
    quota_hdr: &ActiveQuotaHeader,
    cur: usize,
    cols: usize,
    rows: usize,
) -> (Vec<String>, Vec<String>, bool) {
    let marked_count = view
        .accounts
        .iter()
        .filter(|a| view.marked_ids.contains(&a.id))
        .count();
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
    let mut top_lines: Vec<String> = Vec::with_capacity(1 + quota_lines.len());
    top_lines.push(header_line);
    let budget_after_head_and_bottom = rows.saturating_sub(1 + bottom_lines.len());
    if quota_lines.len() <= budget_after_head_and_bottom {
        top_lines.extend(quota_lines);
    }
    (top_lines, bottom_lines, confirm_fully_shown)
}

pub(super) fn render_compact_borderless_dashboard(
    view: &mut TuiFrameView<'_>,
    clean_backend_tag: &str,
    active_slot_id: Option<&str>,
    quota_hdr: &ActiveQuotaHeader,
    cur: usize,
    cols: usize,
    rows: usize,
) -> (String, FrameRenderMeta) {
    if view.detail_view && !view.accounts.is_empty() {
        return render_compact_borderless_detail(
            view,
            clean_backend_tag,
            active_slot_id,
            cur,
            cols,
            rows,
        );
    }

    let (top_lines, bottom_lines, confirm_fully_shown) =
        build_compact_top_and_bottom(view, clean_backend_tag, quota_hdr, cur, cols, rows);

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
        list_lines = render_borderless_account_rows(view, active_slot_id, cur, start, end, cols);
    } else if avail_list_rows == 1 {
        let (start, end) =
            compute_compact_viewport(view.accounts.len(), cur, *view.scroll_offset, 1);
        *view.scroll_offset = start;
        let rows_with_hdr =
            render_borderless_account_rows(view, active_slot_id, cur, start, end, cols);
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
        layout: TuiLayout::CompactBorderless,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}

fn render_borderless_account_rows(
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
    let email_w = cols.saturating_sub(prefix_w + 2 + state_w).max(8);

    let mut out = Vec::with_capacity((end - start) + 1);
    let hdr_idx = format!("{:>idx_w$}", "#");
    let hdr = format!(
        "Sel {hdr_idx}  {}  {}",
        pad_right_display_width("Email", email_w),
        pad_right_display_width("State", state_w),
    );
    out.push(truncate_to_cols(hdr.trim_end(), cols));

    for (rel_idx, acc) in view.accounts[start..end].iter().enumerate() {
        let idx = start + rel_idx;
        let is_active = active_slot_id == Some(acc.id.as_str());
        let marker = format_row_marker(idx == cur, is_active, view.marked_ids.contains(&acc.id));
        let num = format!("{:>idx_w$}", idx + 1);
        let email_cell = truncate_to_cols(&terminal_text(&acc.email), email_w);
        let state = account_state_label(acc.disabled, acc.is_validation_blocked_at(view.now_unix));
        let line = format!(
            "{marker} {num}  {}  {state}",
            pad_right_display_width(&email_cell, email_w),
        );
        out.push(truncate_to_cols(&line, cols));
    }
    out
}

fn render_compact_borderless_detail(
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
    let (bottom_lines, confirm_fully_shown) =
        build_compact_detail_bottom_lines(view, is_sel, cols, rows);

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
        layout: TuiLayout::CompactBorderless,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}

pub(super) fn render_compact_bordered_dashboard(
    view: &mut TuiFrameView<'_>,
    clean_backend_tag: &str,
    active_slot_id: Option<&str>,
    quota_hdr: &ActiveQuotaHeader,
    cur: usize,
    cols: usize,
    rows: usize,
) -> (String, FrameRenderMeta) {
    if view.detail_view && !view.accounts.is_empty() {
        return render_compact_bordered_detail(
            view,
            clean_backend_tag,
            active_slot_id,
            cur,
            cols,
            rows,
        );
    }

    let (top_lines, bottom_lines, confirm_fully_shown) =
        build_compact_top_and_bottom(view, clean_backend_tag, quota_hdr, cur, cols, rows);

    let avail_table_rows = rows.saturating_sub(top_lines.len() + bottom_lines.len());
    let can_render_table =
        avail_table_rows >= 5 || (view.accounts.is_empty() && avail_table_rows >= 4);
    let last_used_cells: Vec<String> = view
        .accounts
        .iter()
        .map(|acc| {
            format_last_used_cell_compact(
                acc,
                active_slot_id == Some(acc.id.as_str()),
                view.now_unix,
            )
        })
        .collect();
    let table_layout = AccountTableLayout::compute(
        view.accounts,
        &last_used_cells,
        TableColMode::Compact5Col,
        cols,
        view.now_unix,
    );

    let mut frame_lines = Vec::with_capacity(rows);
    frame_lines.extend(top_lines);
    if view.accounts.is_empty() {
        *view.scroll_offset = 0;
        if can_render_table {
            for line in table_layout.render_slice(
                view,
                &last_used_cells,
                active_slot_id,
                0,
                (0, 0, false, false),
            ) {
                frame_lines.push(truncate_to_cols(&line, cols));
            }
        }
    } else if can_render_table {
        let max_rows_upper = avail_table_rows.saturating_sub(4).max(1);
        let (start, end, show_top, show_bottom) = compute_viewport_with_indicators(
            view.accounts.len(),
            cur,
            *view.scroll_offset,
            max_rows_upper,
        );
        *view.scroll_offset = start;
        for line in table_layout.render_slice(
            view,
            &last_used_cells,
            active_slot_id,
            cur,
            (start, end, show_top, show_bottom),
        ) {
            frame_lines.push(truncate_to_cols(&line, cols));
        }
    }
    frame_lines.extend(bottom_lines);
    frame_lines.truncate(rows);

    let meta = FrameRenderMeta {
        size: (cols, rows),
        layout: TuiLayout::CompactBordered,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}

fn render_compact_bordered_detail(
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
    let (bottom_lines, confirm_fully_shown) =
        build_compact_detail_bottom_lines(view, is_sel, cols, rows);

    let mut badges = String::new();
    if is_sel {
        badges.push_str(" [*]");
    }
    if is_marked {
        badges.push_str(" [+]");
    }
    let header = truncate_to_cols(
        &format!(
            "[{clean_backend_tag}] Detail {}/{}{badges}",
            cur + 1,
            view.accounts.len()
        ),
        cols,
    );

    let avail_rows = rows.saturating_sub(1 + bottom_lines.len());
    let mut frame_lines = Vec::with_capacity(rows);
    frame_lines.push(header);
    if avail_rows >= 3 {
        frame_lines.extend(render_detail_card_lines(
            acc,
            is_sel,
            is_marked,
            view.detail_scroll,
            view.now_unix,
            cols,
            avail_rows,
        ));
    }
    frame_lines.extend(bottom_lines);
    frame_lines.truncate(rows);

    let meta = FrameRenderMeta {
        size: (cols, rows),
        layout: TuiLayout::CompactBordered,
        confirm_fully_shown,
    };
    (frame_lines.join("\r\n"), meta)
}
