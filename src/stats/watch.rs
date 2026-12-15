use crate::cli::args::{StatsWindowArgs, MAX_STATS_WATCH_INTERVAL_SECS};
use crate::cli::secret_input::{
    ensure_interactive_tty, recv_opt_signal, ExitSignals, TermiosSignalGuard,
    LEAVE_ALT_AND_SHOW_CURSOR,
};
use crate::error::{CliError, CliResult};
use crate::paths::HeadlessPaths;
use crate::stats::extra_dirs::resolve_extra_dir_root;
use crate::stats::{
    collect_token_stats_list_with_now, collect_token_stats_with_now, resolve_child_dir_no_symlink,
    resolve_stats_extra_dirs, resolve_stats_range_spec, resolve_trusted_stats_gemini_dir,
    source_client_specs, verify_stats_root_dir_no_path_echo, FileFingerprint, Probe,
    StatsListViewDto, StatsSource, StatsViewDto, APP_DIR_NAME, CLI_DIR_NAME, CONVERSATIONS_DIR,
    GEMINI_DIR, TOKEN_ARCHIVE_FILE,
};
use crate::terminal::{query_stdout_winsize, terminal_text, truncate_display_width};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

const ENTER_ALT_AND_HIDE_CURSOR: &[u8] = b"\x1b[?1049h\x1b[?25l";
const MIN_WATCH_COLS: usize = 60;
const MIN_WATCH_ROWS: usize = 16;

fn watch_size_supported(cols: usize, rows: usize) -> bool {
    cols >= MIN_WATCH_COLS && rows >= MIN_WATCH_ROWS
}

fn format_watch_too_small_prompt(cols: usize, rows: usize) -> String {
    if cols == 0 || rows == 0 {
        return String::new();
    }
    let msg = format!("Too small {cols}x{rows} · need {MIN_WATCH_COLS}x{MIN_WATCH_ROWS} · q quit");
    truncate_display_width(&msg, cols).0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsWatchView {
    Summary,
    List,
}

impl StatsWatchView {
    pub fn toggle(self) -> Self {
        match self {
            Self::Summary => Self::List,
            Self::List => Self::Summary,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::List => "list",
        }
    }

    pub fn other_label(self) -> &'static str {
        self.toggle().label()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchKey {
    Quit,
    ToggleView,
    Refresh,
}

#[derive(Debug, Clone)]
enum CachedStatsSnapshot {
    Summary(Box<StatsViewDto>),
    List(Box<StatsListViewDto>),
}

impl CachedStatsSnapshot {
    fn render_for_width(&self, cols: usize) -> String {
        match self {
            Self::Summary(v) => v.render_human_for_width(Some(cols)),
            Self::List(v) => v.render_human_for_width(Some(cols)),
        }
    }
}

struct WatchTerminalGuard {
    _sig_guard: Option<TermiosSignalGuard>,
}

impl WatchTerminalGuard {
    fn enter() -> CliResult<Self> {
        let sig_guard = TermiosSignalGuard::try_install_sigquit_alt(libc::STDIN_FILENO);
        if let Some(ref g) = sig_guard {
            g.apply_modified(|raw| {
                raw.c_lflag &= !(libc::ICANON | libc::ECHO);
                raw.c_cc[libc::VMIN] = 1;
                raw.c_cc[libc::VTIME] = 0;
            })
            .map_err(|err| {
                CliError::io(
                    "watch_termios_failed",
                    format!("Cannot configure terminal mode for `stats --watch`: {err}"),
                )
            })?;
        }
        let mut out = io::stdout();
        out.write_all(ENTER_ALT_AND_HIDE_CURSOR)
            .and_then(|_| out.flush())
            .map_err(|err| {
                CliError::io(
                    "watch_alt_screen_failed",
                    format!("Cannot initialize alternate terminal screen: {err}"),
                )
            })?;
        Ok(Self {
            _sig_guard: sig_guard,
        })
    }
}

impl Drop for WatchTerminalGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = out.write_all(LEAVE_ALT_AND_SHOW_CURSOR);
        let _ = out.flush();
    }
}

fn current_terminal_size() -> (usize, usize) {
    if let Some((c, r)) = query_stdout_winsize() {
        return (usize::from(c), usize::from(r));
    }
    crossterm::terminal::size()
        .ok()
        .map_or((0, 0), |(c, r)| (usize::from(c), usize::from(r)))
}

fn map_crossterm_event(ev: Event) -> Option<WatchKey> {
    let Event::Key(key) = ev else {
        return None;
    };
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let plain_or_shift = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
    match key.code {
        KeyCode::Char('q' | 'Q') if plain_or_shift => Some(WatchKey::Quit),
        KeyCode::Char('c' | 'C' | 'd' | 'D') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(WatchKey::Quit)
        }
        KeyCode::Esc if key.modifiers.is_empty() => Some(WatchKey::Quit),
        KeyCode::Tab => Some(WatchKey::ToggleView),
        KeyCode::Char('r' | 'R') if plain_or_shift => Some(WatchKey::Refresh),
        _ => None,
    }
}

fn spawn_stdin_key_listener(
    stop: Arc<AtomicBool>,
) -> (
    mpsc::UnboundedReceiver<WatchKey>,
    Option<std::thread::JoinHandle<()>>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let handle = std::thread::Builder::new()
        .name("agy-stats-watch-keys".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => match event::read() {
                        Ok(ev) => {
                            if let Some(key) = map_crossterm_event(ev) {
                                let is_quit = key == WatchKey::Quit;
                                if is_quit {
                                    let _ = tx.send(key);
                                    break;
                                }
                                let (c, r) = current_terminal_size();
                                if watch_size_supported(c, r) {
                                    let _ = tx.send(key);
                                }
                            }
                        }
                        Err(_) => {
                            let _ = tx.send(WatchKey::Quit);
                            break;
                        }
                    },
                    Ok(false) => {}
                    Err(_) => {
                        let _ = tx.send(WatchKey::Quit);
                        break;
                    }
                }
            }
        })
        .ok();
    (rx, handle)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatsWatchFingerprint {
    entries: Vec<(String, FileFingerprint)>,
}

fn dir_identity(path: &Path) -> Result<FileFingerprint, ()> {
    let meta = fs::metadata(path).map_err(|_| ())?;
    Ok(FileFingerprint {
        dev: meta.dev(),
        ino: meta.ino(),
        size: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
    })
}

fn file_meta_nofollow(path: &Path) -> Result<Option<FileFingerprint>, ()> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(FileFingerprint::from_metadata(&m))),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Ok(None)
        }
        Err(_) => Err(()),
    }
}

fn is_watched_sqlite_filename(raw_name: &[u8]) -> bool {
    [b".db".as_slice(), b".db-wal", b".db-shm", b".db-journal"]
        .into_iter()
        .any(|suf| raw_name.len() > suf.len() && raw_name.ends_with(suf))
}

fn scan_conv_dir_fingerprint(
    conv_dir: &Path,
    key_prefix: &str,
    entries: &mut Vec<(String, FileFingerprint)>,
) -> Result<(), ()> {
    entries.push((format!("dir:{key_prefix}"), dir_identity(conv_dir)?));
    for item in fs::read_dir(conv_dir).map_err(|_| ())? {
        let entry = item.map_err(|_| ())?;
        let fname = entry.file_name();
        let raw_name = fname.as_bytes();
        if !is_watched_sqlite_filename(raw_name) {
            continue;
        }
        if let Some(meta) = file_meta_nofollow(&entry.path())? {
            entries.push((
                format!("file:{key_prefix}/{}", String::from_utf8_lossy(raw_name)),
                meta,
            ));
        }
    }
    Ok(())
}

fn scan_client_dir_fingerprint(
    gemini_dir: &Path,
    client_dir_name: &str,
    include_archive: bool,
    seen_conv_dirs: &mut HashSet<PathBuf>,
    entries: &mut Vec<(String, FileFingerprint)>,
) -> Result<(), ()> {
    let client_dir = match resolve_child_dir_no_symlink(gemini_dir, client_dir_name) {
        Probe::Ready(p) => p,
        Probe::Skip => return Ok(()),
        Probe::Unreadable => return Err(()),
    };
    entries.push((format!("dir:{client_dir_name}"), dir_identity(&client_dir)?));

    if include_archive {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let fname = format!("{TOKEN_ARCHIVE_FILE}{suffix}");
            if let Some(meta) = file_meta_nofollow(&client_dir.join(&fname))? {
                entries.push((format!("file:{client_dir_name}/{fname}"), meta));
            }
        }
    }

    let conv_dir = match resolve_child_dir_no_symlink(&client_dir, CONVERSATIONS_DIR) {
        Probe::Ready(p) => p,
        Probe::Skip => return Ok(()),
        Probe::Unreadable => return Err(()),
    };
    if let Ok(canon) = fs::canonicalize(&conv_dir) {
        seen_conv_dirs.insert(canon);
    }
    scan_conv_dir_fingerprint(
        &conv_dir,
        &format!("{client_dir_name}/{CONVERSATIONS_DIR}"),
        entries,
    )
}

fn scan_extra_dirs_fingerprint(
    extra_dirs: &[PathBuf],
    seen_conv_dirs: &mut HashSet<PathBuf>,
    entries: &mut Vec<(String, FileFingerprint)>,
) -> Result<(), ()> {
    for (root_idx, dir) in extra_dirs.iter().enumerate() {
        let canon_root = match resolve_extra_dir_root(dir) {
            Probe::Ready(p) => p,
            Probe::Skip => continue,
            Probe::Unreadable => return Err(()),
        };
        entries.push((format!("dir:extra/{root_idx}"), dir_identity(&canon_root)?));

        match resolve_child_dir_no_symlink(&canon_root, CONVERSATIONS_DIR) {
            Probe::Ready(conv_dir) => {
                let canon_conv = fs::canonicalize(&conv_dir).map_err(|_| ())?;
                if seen_conv_dirs.insert(canon_conv) {
                    scan_conv_dir_fingerprint(
                        &conv_dir,
                        &format!("extra/{root_idx}/direct/{CONVERSATIONS_DIR}"),
                        entries,
                    )?;
                }
            }
            Probe::Skip => {}
            Probe::Unreadable => return Err(()),
        }

        let mut children = Vec::new();
        for item in fs::read_dir(&canon_root).map_err(|_| ())? {
            let entry = item.map_err(|_| ())?;
            let fname = entry.file_name();
            if fname.as_bytes() == CONVERSATIONS_DIR.as_bytes() {
                continue;
            }
            if entry.file_type().map_err(|_| ())?.is_dir() {
                children.push((
                    String::from_utf8_lossy(fname.as_bytes()).into_owned(),
                    entry.path(),
                ));
            }
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        for (child_idx, (_name, child_path)) in children.into_iter().enumerate() {
            entries.push((
                format!("dir:extra/{root_idx}/child/{child_idx}"),
                dir_identity(&child_path)?,
            ));
            match resolve_child_dir_no_symlink(&child_path, CONVERSATIONS_DIR) {
                Probe::Ready(conv_dir) => {
                    let canon_conv = fs::canonicalize(&conv_dir).map_err(|_| ())?;
                    if seen_conv_dirs.insert(canon_conv) {
                        scan_conv_dir_fingerprint(
                            &conv_dir,
                            &format!("extra/{root_idx}/child/{child_idx}/{CONVERSATIONS_DIR}"),
                            entries,
                        )?;
                    }
                }
                Probe::Skip => {}
                Probe::Unreadable => return Err(()),
            }
        }
    }
    Ok(())
}

/// Pure read-only metadata fingerprint of watched SQLite sources below `.gemini` and configured
/// extra session directories. Returns `None` on transient I/O errors so callers force a full scan.
pub(crate) fn compute_stats_watch_fingerprint_with_extra_dirs(
    home_dir: &Path,
    source: StatsSource,
    extra_dirs: &[PathBuf],
) -> Option<StatsWatchFingerprint> {
    let mut entries = Vec::new();
    let mut seen_conv_dirs = HashSet::new();

    match resolve_trusted_stats_gemini_dir(home_dir) {
        Probe::Ready(gemini_dir) => {
            entries.push((format!("dir:{GEMINI_DIR}"), dir_identity(&gemini_dir).ok()?));
            for &(dir_name, include_archive) in source_client_specs(source) {
                scan_client_dir_fingerprint(
                    &gemini_dir,
                    dir_name,
                    include_archive,
                    &mut seen_conv_dirs,
                    &mut entries,
                )
                .ok()?;
            }
            for default_dir in [CLI_DIR_NAME, APP_DIR_NAME] {
                if let Probe::Ready(cdir) = resolve_child_dir_no_symlink(&gemini_dir, default_dir) {
                    if let Probe::Ready(conv) =
                        resolve_child_dir_no_symlink(&cdir, CONVERSATIONS_DIR)
                    {
                        if let Ok(canon) = fs::canonicalize(&conv) {
                            seen_conv_dirs.insert(canon);
                        }
                    }
                }
            }
        }
        Probe::Skip => {}
        Probe::Unreadable => return None,
    }

    if source != StatsSource::App && !extra_dirs.is_empty() {
        scan_extra_dirs_fingerprint(extra_dirs, &mut seen_conv_dirs, &mut entries).ok()?;
    }
    entries.sort();
    Some(StatsWatchFingerprint { entries })
}

/// Compose a height- and width-bounded frame. Below `60x16`, emit a single-line safe prompt.
pub(crate) fn build_watch_frame(
    rendered_body: &str,
    view: StatsWatchView,
    interval_secs: u64,
    updated_hms: &str,
    transient_warning: Option<&str>,
    cols: usize,
    rows: usize,
) -> String {
    if cols == 0 || rows == 0 {
        return String::new();
    }
    if !watch_size_supported(cols, rows) {
        return format_watch_too_small_prompt(cols, rows);
    }

    let footer_full = format!(
        "Live [{}]: every {}s · updated {} · Tab {} · r refresh · q/Esc quit",
        view.label(),
        interval_secs,
        updated_hms,
        view.other_label()
    );
    let footer_raw = if UnicodeWidthStr::width(footer_full.as_str()) <= cols {
        footer_full
    } else {
        format!(
            "Live [{}] {}s · {} · Tab {} · r · q quit",
            view.label(),
            interval_secs,
            updated_hms,
            view.other_label()
        )
    };
    let footer = truncate_display_width(&footer_raw, cols).0;

    let mut footer_lines = Vec::with_capacity(2);
    if let Some(warn) = transient_warning.filter(|w| !w.trim().is_empty()) {
        let clean = terminal_text(warn)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let warn_line = format!("Warning: {clean} (retrying)");
        footer_lines.push(truncate_display_width(&warn_line, cols).0);
    }
    footer_lines.push(footer);

    let body_budget = rows.saturating_sub(footer_lines.len());
    let mut raw_body_lines: Vec<&str> = rendered_body.lines().collect();
    if view == StatsWatchView::Summary && rows < 20 && raw_body_lines.len() > body_budget {
        let is_rule = |line: &str| {
            let trimmed = line.trim();
            !trimmed.is_empty() && trimmed.chars().all(|c| c == '─')
        };
        raw_body_lines.retain(|line| {
            !line.trim().is_empty() && *line != "Models (sorted by total tokens)" && !is_rule(line)
        });
    }
    let mut out_lines = Vec::with_capacity(rows);

    if raw_body_lines.len() <= body_budget {
        for line in &raw_body_lines {
            out_lines.push(truncate_display_width(line, cols).0);
        }
        if !raw_body_lines.is_empty() && raw_body_lines.len() < body_budget {
            out_lines.push(String::new());
        }
    } else {
        let kept = body_budget.saturating_sub(1);
        let omitted = raw_body_lines.len() - kept;
        for line in raw_body_lines.iter().take(kept) {
            out_lines.push(truncate_display_width(line, cols).0);
        }
        let trunc_note = format!("... ({omitted} more line(s) — resize terminal to view)");
        out_lines.push(truncate_display_width(&trunc_note, cols).0);
    }

    out_lines.extend(footer_lines);
    out_lines.truncate(rows);
    out_lines.join("\n")
}

fn write_ansi_watch_frame(frame: &str) -> CliResult<()> {
    let mut buf = String::with_capacity(frame.len() + 128);
    buf.push_str("\x1b[H");
    for (idx, line) in frame.split('\n').enumerate() {
        if idx > 0 {
            buf.push_str("\r\n");
        }
        buf.push_str(line);
        buf.push_str("\x1b[K");
    }
    buf.push_str("\x1b[J");

    let mut out = io::stdout();
    out.write_all(buf.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|e| {
            CliError::io(
                "watch_draw_failed",
                format!("Failed to draw watch frame: {e}"),
            )
        })
}

fn collect_snapshot_sync(
    paths: &HeadlessPaths,
    args: &StatsWindowArgs,
    extra_dirs: &[PathBuf],
    view: StatsWatchView,
    now: &jiff::Zoned,
) -> CliResult<CachedStatsSnapshot> {
    match view {
        StatsWatchView::Summary => collect_token_stats_with_now(paths, args, extra_dirs, now)
            .map(Box::new)
            .map(CachedStatsSnapshot::Summary),
        StatsWatchView::List => collect_token_stats_list_with_now(paths, args, extra_dirs, now)
            .map(Box::new)
            .map(CachedStatsSnapshot::List),
    }
}

fn now_local_hms_and_date() -> (String, jiff::civil::Date) {
    let now = jiff::Zoned::now();
    (now.strftime("%H:%M:%S").to_string(), now.date())
}

/// Interactive read-only live monitor for `stats summary --watch` and `stats list --watch`.
pub async fn run_stats_watch(
    paths: &HeadlessPaths,
    args: &StatsWindowArgs,
    initial_view: StatsWatchView,
    interval_secs: u64,
) -> CliResult<()> {
    run_stats_watch_with_extra_dirs(paths, args, &[], initial_view, interval_secs).await
}

pub async fn run_stats_watch_with_extra_dirs(
    paths: &HeadlessPaths,
    args: &StatsWindowArgs,
    config_extra_dirs: &[String],
    initial_view: StatsWatchView,
    interval_secs: u64,
) -> CliResult<()> {
    if !(1..=MAX_STATS_WATCH_INTERVAL_SECS).contains(&interval_secs) {
        return Err(CliError::usage(format!(
            "`--watch` interval must be between 1 and {MAX_STATS_WATCH_INTERVAL_SECS} seconds."
        )));
    }
    verify_stats_root_dir_no_path_echo(&paths.home_dir, "Home")?;
    let extra_dirs =
        resolve_stats_extra_dirs(&paths.home_dir, config_extra_dirs, &args.extra_dirs)?;
    let _ = resolve_stats_range_spec(args, jiff::Zoned::now().date())?;
    ensure_interactive_tty("stats --watch")?;

    let mut exit_sigs = ExitSignals::install();
    let mut sigwinch =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change()).ok();
    let _term_guard = WatchTerminalGuard::enter()?;

    let stop_keys = Arc::new(AtomicBool::new(false));
    let (mut key_rx, key_thread) = spawn_stdin_key_listener(Arc::clone(&stop_keys));

    let source: StatsSource = args.effective_source().into();
    let mut active_view = initial_view;
    let mut cached_snapshot: Option<CachedStatsSnapshot> = None;
    let mut last_fingerprint: Option<StatsWatchFingerprint> = None;
    let mut last_date: Option<jiff::civil::Date> = None;
    let mut transient_warning: Option<String> = None;
    let mut last_updated_hms = now_local_hms_and_date().0;

    let period = Duration::from_secs(interval_secs);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut need_scan = true;
    let mut need_redraw = true;
    let mut last_rendered_size: Option<(usize, usize)> = None;

    let key_allowed_for_screen = |last_rendered: Option<(usize, usize)>| -> bool {
        let live = current_terminal_size();
        watch_size_supported(live.0, live.1) && last_rendered == Some(live)
    };

    loop {
        if need_scan {
            let paths_c = paths.clone();
            let args_c = args.clone();
            let extra_c = extra_dirs.clone();
            let view_c = active_view;
            let home_c = paths.home_dir.clone();

            let mut scan_handle = tokio::task::spawn_blocking(move || {
                let scan_now = jiff::Zoned::now();
                let scan_date = scan_now.date();
                let fp = compute_stats_watch_fingerprint_with_extra_dirs(&home_c, source, &extra_c);
                let res = collect_snapshot_sync(&paths_c, &args_c, &extra_c, view_c, &scan_now);
                (scan_date, fp, res)
            });

            let mut aborted_early = false;
            let mut follow_up_scan = false;
            let scan_outcome = loop {
                tokio::select! {
                    res = &mut scan_handle => break Some(res),
                    _ = exit_sigs.recv() => {
                        aborted_early = true;
                        break None;
                    }
                    maybe_key = key_rx.recv() => match maybe_key {
                        None | Some(WatchKey::Quit) => {
                            aborted_early = true;
                            break None;
                        }
                        Some(WatchKey::ToggleView) => {
                            if key_allowed_for_screen(last_rendered_size) {
                                active_view = active_view.toggle();
                                follow_up_scan = true;
                            }
                        }
                        Some(WatchKey::Refresh) => {
                            if key_allowed_for_screen(last_rendered_size) {
                                follow_up_scan = true;
                            }
                        }
                    },
                }
            };
            if aborted_early {
                break;
            }
            if let Some(join_res) = scan_outcome {
                last_updated_hms = now_local_hms_and_date().0;
                match join_res {
                    Ok((scan_date, fp, Ok(snap))) => {
                        cached_snapshot = Some(snap);
                        last_fingerprint = fp;
                        last_date = Some(scan_date);
                        transient_warning = None;
                    }
                    Ok((_, _, Err(err))) => {
                        transient_warning = Some(err.message);
                    }
                    Err(join_err) => {
                        transient_warning = Some(format!("Stats refresh task failed: {join_err}"));
                    }
                }
            }
            need_scan = follow_up_scan;
            need_redraw = true;
            if follow_up_scan {
                ticker.reset();
                continue;
            }
        }

        if need_redraw {
            let prev_was_small =
                last_rendered_size.is_some_and(|(c, r)| !watch_size_supported(c, r));
            let (cols, rows) = current_terminal_size();
            let now_supported = watch_size_supported(cols, rows);
            let body = if now_supported {
                cached_snapshot
                    .as_ref()
                    .map(|s| s.render_for_width(cols))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let frame = build_watch_frame(
                &body,
                active_view,
                interval_secs,
                &last_updated_hms,
                transient_warning.as_deref(),
                cols,
                rows,
            );
            if write_ansi_watch_frame(&frame).is_err() {
                break;
            }
            last_rendered_size = Some((cols, rows));
            need_redraw = false;
            if prev_was_small && now_supported {
                let mut saw_quit = false;
                while let Ok(k) = key_rx.try_recv() {
                    if k == WatchKey::Quit {
                        saw_quit = true;
                        break;
                    }
                }
                if saw_quit {
                    break;
                }
            }
        }

        tokio::select! {
            _ = ticker.tick() => {
                let (hms, today) = now_local_hms_and_date();
                let home_c = paths.home_dir.clone();
                let extra_c = extra_dirs.clone();
                let fp_opt = tokio::task::spawn_blocking(move || {
                    compute_stats_watch_fingerprint_with_extra_dirs(&home_c, source, &extra_c)
                })
                .await
                .ok()
                .flatten();

                let date_changed = last_date != Some(today);
                let fp_changed = match (&last_fingerprint, &fp_opt) {
                    (Some(prev), Some(curr)) => prev != curr,
                    _ => true,
                };
                if date_changed || fp_changed || transient_warning.is_some() || cached_snapshot.is_none() {
                    need_scan = true;
                } else {
                    last_updated_hms = hms;
                    need_redraw = true;
                }
            }
            _ = recv_opt_signal(&mut sigwinch) => need_redraw = true,
            _ = exit_sigs.recv() => break,
            maybe_key = key_rx.recv() => match maybe_key {
                None | Some(WatchKey::Quit) => break,
                Some(WatchKey::ToggleView) => {
                    if key_allowed_for_screen(last_rendered_size) {
                        active_view = active_view.toggle();
                        ticker.reset();
                        need_scan = true;
                    } else {
                        need_redraw = true;
                    }
                }
                Some(WatchKey::Refresh) => {
                    if key_allowed_for_screen(last_rendered_size) {
                        ticker.reset();
                        need_scan = true;
                    } else {
                        need_redraw = true;
                    }
                }
            },
        }
    }

    stop_keys.store(true, Ordering::Relaxed);
    if let Some(handle) = key_thread {
        let _ = handle.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use std::os::unix::fs::symlink;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn build_watch_frame_renders_supported_sizes_and_single_line_prompt_when_small() {
        let body =
            "Source : all\nRange  : today\n\nSummary\n  line 1\n  line 2\n  line 3\n  line 4";

        let full = build_watch_frame(
            body,
            StatsWatchView::Summary,
            3,
            "10:52:14",
            Some("SQLite busy\x1b[31m"),
            100,
            24,
        );
        let lines: Vec<&str> = full.lines().collect();
        assert!(lines.len() <= 24);
        assert!(full.contains("Warning: SQLite busy") && full.contains("(retrying)"));
        assert!(!full.contains('\x1b'));
        assert!(lines.last().unwrap().contains(
            "Live [summary]: every 3s · updated 10:52:14 · Tab list · r refresh · q/Esc quit"
        ));

        let tall_body = (0..40)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        for (cols, rows) in [(60usize, 16usize), (79, 20), (80, 16), (80, 24)] {
            let clipped = build_watch_frame(
                &tall_body,
                StatsWatchView::List,
                3,
                "10:52:14",
                None,
                cols,
                rows,
            );
            let clipped_lines: Vec<&str> = clipped.lines().collect();
            assert_eq!(clipped_lines.len(), rows);
            assert!(clipped_lines[rows - 2].contains("more line(s)"));
            assert!(clipped_lines[rows - 1].contains("Live [list]"));
            assert!(
                clipped_lines
                    .iter()
                    .all(|l| UnicodeWidthStr::width(*l) <= cols),
                "watch frame overflowed {cols}x{rows}"
            );
        }

        let summary_60 = build_watch_frame(
            body,
            StatsWatchView::Summary,
            3,
            "10:52:14",
            Some("SQLite busy"),
            60,
            16,
        );
        assert!(summary_60.contains("Summary") && summary_60.contains("Warning: SQLite busy"));
        assert!(summary_60.contains("Live [summary] 3s · 10:52:14 · Tab list · r · q quit"));

        let s16 = "Source : cli\nRange  : today\n\nSummary\n  Total input : 10K\n  Total output: 400\n  Cached : 8K\n  Uncached : 2K\n  Hit : 80%\n  Reqs : 1\n  TTFT : 1s\n  TPS : 200\n\nModels (sorted by total tokens)\n  Model Reqs Input Hit% Total\n  ───────────────────────────\n  Gemini 4 Carbon 1 10K 80% 10K";
        let f16 = build_watch_frame(s16, StatsWatchView::Summary, 2, "10:52:14", None, 60, 16);
        assert!(f16.lines().count() <= 16 && f16.contains("Hit%") && f16.contains("Gemini 4"));
        let f20 = build_watch_frame(s16, StatsWatchView::Summary, 2, "10:52:14", None, 60, 20);
        assert!(f20.contains("Models (sorted by total tokens)") && f20.contains("────"));

        let small = build_watch_frame(body, StatsWatchView::Summary, 3, "10:52:14", None, 59, 24);
        assert_eq!(small, format_watch_too_small_prompt(59, 24));
        let short = build_watch_frame(body, StatsWatchView::Summary, 3, "10:52:14", None, 60, 15);
        assert_eq!(short, format_watch_too_small_prompt(60, 15));
        let tiny = build_watch_frame(body, StatsWatchView::Summary, 3, "10:52:14", None, 20, 5);
        assert!(UnicodeWidthStr::width(tiny.as_str()) <= 20);
        assert_eq!(
            build_watch_frame(body, StatsWatchView::Summary, 3, "10:52:14", None, 0, 24),
            ""
        );
    }

    #[test]
    fn watch_fingerprint_detects_sqlite_and_sidecar_changes_and_handles_symlinks() {
        let compute_fp =
            |h: &Path, s: StatsSource| compute_stats_watch_fingerprint_with_extra_dirs(h, s, &[]);
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cli_conv = home.join(".gemini/antigravity-cli/conversations");
        let app_dir = home.join(".gemini/antigravity");
        fs::create_dir_all(&cli_conv).unwrap();
        fs::create_dir_all(app_dir.join("conversations")).unwrap();

        let fp0_cli = compute_fp(home, StatsSource::Cli).unwrap();
        fs::write(cli_conv.join("notes.txt"), b"hello").unwrap();
        assert_eq!(compute_fp(home, StatsSource::Cli).unwrap(), fp0_cli);

        fs::write(cli_conv.join("conv1.db"), b"sqlite-stub").unwrap();
        let fp1_cli = compute_fp(home, StatsSource::Cli).unwrap();
        assert_ne!(fp1_cli, fp0_cli);

        fs::write(cli_conv.join("conv1.db-wal"), b"wal-frame-1").unwrap();
        let fp2_cli = compute_fp(home, StatsSource::Cli).unwrap();
        assert_ne!(fp2_cli, fp1_cli);

        fs::write(cli_conv.join("conv1.db-journal"), b"jrn").unwrap();
        let fp3_cli = compute_fp(home, StatsSource::Cli).unwrap();
        assert_ne!(fp3_cli, fp2_cli);

        fs::write(app_dir.join("token_usage_archive.db"), b"arch-v1").unwrap();
        assert_eq!(compute_fp(home, StatsSource::Cli).unwrap(), fp3_cli);
        let fp1_app = compute_fp(home, StatsSource::App).unwrap();
        fs::write(app_dir.join("token_usage_archive.db"), b"arch-v2-longer").unwrap();
        assert_ne!(compute_fp(home, StatsSource::App).unwrap(), fp1_app);

        let sym_tmp = tempfile::tempdir().unwrap();
        symlink(home.join(".gemini"), sym_tmp.path().join(".gemini")).unwrap();
        assert_eq!(
            compute_fp(sym_tmp.path(), StatsSource::All).unwrap(),
            compute_fp(home, StatsSource::All).unwrap()
        );

        let child_sym_tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(child_sym_tmp.path().join(".gemini")).unwrap();
        symlink(
            home.join(".gemini/antigravity-cli"),
            child_sym_tmp.path().join(".gemini/antigravity-cli"),
        )
        .unwrap();
        let child_sym_fp = compute_fp(child_sym_tmp.path(), StatsSource::Cli).unwrap();
        assert_eq!(child_sym_fp.entries.len(), 1);
        assert_eq!(child_sym_fp.entries[0].0, "dir:.gemini");
    }

    #[test]
    fn map_crossterm_event_dispatches_watch_keys_and_ignores_arrows_and_alt() {
        let k = |code, mods| Event::Key(KeyEvent::new(code, mods));
        assert_eq!(
            map_crossterm_event(k(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(WatchKey::Quit)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(WatchKey::Quit)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Some(WatchKey::Quit)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Esc, KeyModifiers::NONE)),
            Some(WatchKey::Quit)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Tab, KeyModifiers::NONE)),
            Some(WatchKey::ToggleView)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Char('R'), KeyModifiers::SHIFT)),
            Some(WatchKey::Refresh)
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Up, KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            map_crossterm_event(k(KeyCode::Char('q'), KeyModifiers::ALT)),
            None
        );
    }
}
