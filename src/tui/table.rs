use super::detail::account_state_label;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TableColMode {
    Compact5Col,
    Standard5Col,
    Standard6ColWithId,
}

impl TableColMode {
    fn show_id_col(self) -> bool {
        matches!(self, Self::Standard6ColWithId)
    }

    fn is_compact(self) -> bool {
        matches!(self, Self::Compact5Col)
    }

    fn last_used_header(self) -> &'static str {
        if self.is_compact() {
            "Last Used"
        } else {
            "Last Used (dur)"
        }
    }

    fn state_label(self, disabled: bool, validation_blocked: bool) -> &'static str {
        if self.is_compact() && !disabled && validation_blocked {
            "verify"
        } else {
            account_state_label(disabled, validation_blocked)
        }
    }
}

pub(super) struct AccountTableLayout {
    mode: TableColMode,
    idx_col_w: usize,
    sel_col_w: usize,
    id_col_w: usize,
    email_col_budget: usize,
    last_used_col_w: usize,
    state_col_w: usize,
}

impl AccountTableLayout {
    pub(super) fn compute(
        accounts: &[crate::domain::account::AccountRecord],
        last_used_cells: &[String],
        mode: TableColMode,
        cols: usize,
        now_unix: i64,
    ) -> Self {
        let show_id = mode.show_id_col();
        let num_table_cols = 5 + usize::from(show_id);
        let table_border_overhead = 3 * num_table_cols + 1;
        let idx_col_w = accounts.len().max(1).to_string().len().max(3);
        let sel_col_w = 3usize;
        let id_col_w = if show_id {
            accounts
                .iter()
                .map(|a| display_width(&terminal_text(&a.id)))
                .max()
                .unwrap_or(2)
                .clamp(2, 36)
        } else {
            0
        };
        let hdr_w = display_width(mode.last_used_header());
        let max_last_w = if mode.is_compact() { hdr_w } else { 22 };
        let last_used_col_w = last_used_cells
            .iter()
            .map(|s| display_width(s))
            .max()
            .unwrap_or(hdr_w)
            .clamp(hdr_w, max_last_w);
        let max_state_w = if mode.is_compact() { 8 } else { 14 };
        let state_col_w = accounts
            .iter()
            .map(|a| {
                display_width(mode.state_label(a.disabled, a.is_validation_blocked_at(now_unix)))
            })
            .max()
            .unwrap_or(5)
            .clamp(5, max_state_w);
        let non_email_total = table_border_overhead
            + idx_col_w
            + sel_col_w
            + id_col_w
            + last_used_col_w
            + state_col_w;
        Self {
            mode,
            idx_col_w,
            sel_col_w,
            id_col_w,
            email_col_budget: cols.saturating_sub(non_email_total).max(5),
            last_used_col_w,
            state_col_w,
        }
    }

    fn make_dots_row(&self, label: String) -> Vec<String> {
        let mut r = vec!["...".into(), String::new()];
        if self.mode.show_id_col() {
            r.push(String::new());
        }
        r.push(truncate_to_cols(&label, self.email_col_budget));
        r.push(String::new());
        r.push(String::new());
        r
    }

    pub(super) fn render_slice(
        &self,
        view: &TuiFrameView<'_>,
        last_used_cells: &[String],
        active_slot_id: Option<&str>,
        cur: usize,
        window: (usize, usize, bool, bool),
    ) -> Vec<String> {
        let (start, end, show_top_dots, show_bottom_dots) = window;
        let show_id = self.mode.show_id_col();
        let is_compact = self.mode.is_compact();

        let mut widths = vec![self.idx_col_w, self.sel_col_w];
        let mut headers = vec!["#".to_string(), "Sel".to_string()];
        if show_id {
            widths.push(self.id_col_w);
            headers.push("ID".to_string());
        }
        widths.push(self.email_col_budget);
        headers.push("Email".into());
        widths.push(self.last_used_col_w);
        headers.push(self.mode.last_used_header().into());
        widths.push(self.state_col_w);
        headers.push("State".into());

        let mut data_rows: Vec<Vec<String>> = Vec::new();
        if show_top_dots && start > 0 {
            data_rows.push(self.make_dots_row(format!("... ({start} more above)")));
        }
        for (idx, acc) in view.accounts.iter().enumerate().take(end).skip(start) {
            let is_active = active_slot_id == Some(acc.id.as_str());
            let pointer =
                format_row_marker(idx == cur, is_active, view.marked_ids.contains(&acc.id));
            let state = self
                .mode
                .state_label(acc.disabled, acc.is_validation_blocked_at(view.now_unix));
            let mut r = vec![(idx + 1).to_string(), pointer.to_string()];
            if show_id {
                r.push(truncate_to_cols(&terminal_text(&acc.id), self.id_col_w));
            }
            let raw_email = if is_compact {
                terminal_text(&acc.email)
            } else {
                format_account_email_with_label(acc)
            };
            r.push(truncate_to_cols(&raw_email, self.email_col_budget));
            r.push(truncate_to_cols(
                &last_used_cells[idx],
                self.last_used_col_w,
            ));
            r.push(truncate_to_cols(state, self.state_col_w));
            data_rows.push(r);
        }
        if show_bottom_dots && end < view.accounts.len() {
            data_rows.push(
                self.make_dots_row(format!("... ({} more below)", view.accounts.len() - end)),
            );
        }
        for (c_idx, w) in widths.iter_mut().enumerate() {
            let content_max = std::iter::once(&headers[c_idx])
                .chain(data_rows.iter().map(|r| &r[c_idx]))
                .map(|s| display_width(s))
                .max()
                .unwrap_or(0);
            *w = if is_compact && c_idx == 2 {
                // Keep Compact5Col table spanning cleanly across available width without shrinking jaggedly.
                self.email_col_budget.max(content_max)
            } else {
                content_max
            };
        }
        let rule = |l: char, m: char, r: char, ch: &str| {
            let segs: Vec<String> = widths.iter().map(|w| ch.repeat(w + 2)).collect();
            format!("{l}{}{r}", segs.join(&m.to_string()))
        };
        let fmt_row = |cells: &[String]| {
            let body: Vec<String> = cells
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let pad = widths[i].saturating_sub(display_width(s));
                    if i == 0 {
                        format!(" {}{s} ", " ".repeat(pad))
                    } else {
                        format!(" {} ", pad_right_display_width(s, widths[i]))
                    }
                })
                .collect();
            format!("│{}│", body.join("│"))
        };
        let mut out = Vec::with_capacity(data_rows.len() + 4);
        out.push(rule('┌', '┬', '┐', "─"));
        out.push(fmt_row(&headers));
        out.push(rule('╞', '╪', '╡', "═"));
        for row in &data_rows {
            out.push(fmt_row(row));
        }
        out.push(rule('└', '┴', '┘', "─"));
        out
    }
}

pub(super) fn compute_viewport_with_indicators(
    total: usize,
    cur: usize,
    prev_offset: usize,
    row_budget: usize,
) -> (usize, usize, bool, bool) {
    if total == 0 || row_budget == 0 {
        return (0, 0, false, false);
    }
    let cur = cur.min(total - 1);
    if total <= row_budget {
        return (0, total, false, false);
    }
    if row_budget == 1 {
        return (cur, cur + 1, false, false);
    }
    if row_budget == 2 {
        return if cur == 0 {
            (0, 1, false, true)
        } else if cur + 1 == total {
            (cur, total, true, false)
        } else {
            (cur, cur + 1, false, true)
        };
    }

    // `row_budget >= 3 && total > row_budget`:
    // Top state (`start == 0`): 0 top dots + `(row_budget - 1)` accounts + 1 bottom dots = `row_budget` rows.
    // Middle state (`0 < start < bot_start`): 1 top dots + `(row_budget - 2)` accounts + 1 bottom dots = `row_budget` rows.
    // Bottom state (`end == total`): 1 top dots + `(row_budget - 1)` accounts + 0 bottom dots = `row_budget` rows.
    let edge_cap = row_budget - 1;
    let bot_start = total - edge_cap;
    let mid_cap = row_budget - 2;

    if cur == 0 || (prev_offset == 0 && cur < edge_cap) {
        (0, edge_cap, false, true)
    } else if cur + 1 == total || (prev_offset >= bot_start && cur >= bot_start) {
        (bot_start, total, true, false)
    } else {
        let max_mid_start = total - 1 - mid_cap;
        let mut start = prev_offset.clamp(1, max_mid_start);
        if cur < start {
            start = cur;
        }
        if cur >= start + mid_cap {
            start = cur + 1 - mid_cap;
        }
        start = start.clamp(1, max_mid_start);
        (start, start + mid_cap, true, true)
    }
}
