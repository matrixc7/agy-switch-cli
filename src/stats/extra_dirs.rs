use super::aggregate::CandidateDb;
use super::sqlite::{
    discover_conv_dir_db_candidates, is_notdir_or_loop, is_strict_normalized_abs_path,
    resolve_child_dir_no_symlink, Probe,
};
use super::*;

fn normalize_clean_abs_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        out.push(comp.as_os_str());
    }
    out
}

/// Validate and normalize one extra session directory specification without echoing raw paths in
/// error messages. Accepts absolute paths or `~/`-prefixed paths, rejecting relative paths and
/// any `.` or `..` path segments.
pub(super) fn parse_stats_extra_dir_entry(home_dir: &Path, raw: &str) -> CliResult<PathBuf> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(CliError::usage(
            "Invalid stats extra directory: expected a non-empty absolute path or `~/...`.",
        ));
    }
    if raw.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(CliError::usage(
            "Invalid stats extra directory: `.` and `..` path segments are not allowed.",
        ));
    }
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        if rest.is_empty() || rest.starts_with('/') {
            return Err(CliError::usage(
                "Invalid stats extra directory: expected a normalized `~/...` path.",
            ));
        }
        home_dir.join(rest)
    } else if raw.starts_with('/') {
        PathBuf::from(raw)
    } else {
        return Err(CliError::usage(
            "Invalid stats extra directory: expected an absolute path or `~/...`.",
        ));
    };
    let clean = normalize_clean_abs_path(&expanded);
    if !is_strict_normalized_abs_path(&clean) {
        return Err(CliError::usage(
            "Invalid stats extra directory: path must be a normalized absolute directory.",
        ));
    }
    Ok(clean)
}

/// Merge and lexically deduplicate `config.json` (`stats.extra_dirs`) and CLI (`--extra-dir`)
/// entries while preserving order.
pub fn resolve_stats_extra_dirs(
    home_dir: &Path,
    config_dirs: &[String],
    cli_dirs: &[String],
) -> CliResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in config_dirs.iter().chain(cli_dirs.iter()) {
        let resolved = parse_stats_extra_dir_entry(home_dir, raw)?;
        if seen.insert(resolved.clone()) {
            out.push(resolved);
        }
    }
    Ok(out)
}

/// Canonicalize an extra session root (allowing a legitimate symlinked base directory) without
/// echoing raw paths.
pub(super) fn resolve_extra_dir_root(dir: &Path) -> Probe<PathBuf> {
    if !is_strict_normalized_abs_path(dir) {
        return Probe::Skip;
    }
    let canon = match fs::canonicalize(dir) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound || is_notdir_or_loop(&e) => {
            return Probe::Skip
        }
        Err(_) => return Probe::Unreadable,
    };
    match fs::metadata(&canon) {
        Ok(m) if m.is_dir() => Probe::Ready(canon),
        Ok(_) => Probe::Skip,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Probe::Skip,
        Err(_) => Probe::Unreadable,
    }
}

/// Enumerate sorted 1-level real child directories under `canon_root` (excluding `conversations`
/// and never following symlinks). Returns `(sorted_children, had_partial_entry_err)` on `Ok`, or
/// `Err(())` if `canon_root` itself cannot be opened.
pub(super) fn list_extra_root_child_dirs(canon_root: &Path) -> Result<(Vec<PathBuf>, bool), ()> {
    let rd = fs::read_dir(canon_root).map_err(|_| ())?;
    let mut children = Vec::new();
    let mut had_err = false;
    for item in rd {
        let Ok(entry) = item else {
            had_err = true;
            continue;
        };
        let fname = entry.file_name();
        if fname.as_bytes() == CONVERSATIONS_DIR.as_bytes() {
            continue;
        }
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => {
                let child_key = String::from_utf8_lossy(fname.as_bytes()).into_owned();
                children.push((child_key, entry.path()));
            }
            Ok(_) => {}
            Err(_) => had_err = true,
        }
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((children.into_iter().map(|(_, p)| p).collect(), had_err))
}

/// Discover `conversations` directories under one canonicalized extra root in two supported shapes
/// (max depth 1, never following child symlinks outside the configured root):
/// 1. `<root>/conversations` (single `--app-data-dir`)
/// 2. `<root>/<child>/conversations` (one-level multi-session parent dir)
pub(super) fn discover_extra_conv_dirs(
    canon_root: &Path,
    unreadable_databases: &mut u64,
) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    match resolve_child_dir_no_symlink(canon_root, CONVERSATIONS_DIR) {
        Probe::Ready(conv_dir) => found.push(("direct".to_string(), conv_dir)),
        Probe::Skip => {}
        Probe::Unreadable => {
            *unreadable_databases = unreadable_databases.saturating_add(1);
        }
    }

    let (children, had_err) = match list_extra_root_child_dirs(canon_root) {
        Ok(pair) => pair,
        Err(()) => {
            *unreadable_databases = unreadable_databases.saturating_add(1);
            return found;
        }
    };
    if had_err {
        *unreadable_databases = unreadable_databases.saturating_add(1);
    }

    for (child_idx, child_path) in children.into_iter().enumerate() {
        match resolve_child_dir_no_symlink(&child_path, CONVERSATIONS_DIR) {
            Probe::Ready(conv_dir) => {
                found.push((format!("child/{child_idx}"), conv_dir));
            }
            Probe::Skip => {}
            Probe::Unreadable => {
                *unreadable_databases = unreadable_databases.saturating_add(1);
            }
        }
    }
    found
}

/// Discover SQLite candidate databases under configured extra session directories when scanning
/// `all` or `cli` sources, skipping any `conversations` directory whose canonical path was already
/// covered by official default roots or an earlier extra directory.
pub(super) fn discover_extra_dirs_db_candidates(
    extra_dirs: &[PathBuf],
    seen_conv_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<CandidateDb>,
    unreadable_databases: &mut u64,
) {
    for (root_idx, dir) in extra_dirs.iter().enumerate() {
        let canon_root = match resolve_extra_dir_root(dir) {
            Probe::Ready(p) => p,
            Probe::Skip => continue,
            Probe::Unreadable => {
                *unreadable_databases = unreadable_databases.saturating_add(1);
                continue;
            }
        };
        let conv_dirs = discover_extra_conv_dirs(&canon_root, unreadable_databases);
        for (slot_tag, conv_dir) in conv_dirs {
            let Ok(canon_conv) = fs::canonicalize(&conv_dir) else {
                *unreadable_databases = unreadable_databases.saturating_add(1);
                continue;
            };
            if !seen_conv_dirs.insert(canon_conv) {
                continue;
            }
            let prefix = format!("extra/{root_idx}/{slot_tag}/{CONVERSATIONS_DIR}");
            discover_conv_dir_db_candidates(&conv_dir, &prefix, out, unreadable_databases);
        }
    }
}
