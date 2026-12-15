use super::*;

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
