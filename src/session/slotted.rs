use crate::error::{CliError, CliResult};
use crate::paths::HeadlessPaths;
use crate::session::backend::{
    detect_dbus_session_socket_warning, BackendPreWriteSnapshot, BackendReplicaInspection,
    CredentialBackend, SlotInspectState,
};
use crate::session::payload::{
    extract_session_token_from_bytes, parse_session_payload_bytes, ExtractedSessionToken,
};
use crate::store::fs_atomic::{
    ensure_private_dir, map_io_error, read_regular_file_opt_bounded, remove_file_durable,
    write_atomic_durable, MAX_STORE_FILE_BYTES,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Upstream `agy 1.6.0+` / App `44.9.1+` `slottedTokenStorage` active mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotMode {
    #[default]
    Legacy,
    Unified,
}

impl SlotMode {
    pub fn from_is_unified(is_unified: bool) -> Self {
        if is_unified {
            Self::Unified
        } else {
            Self::Legacy
        }
    }
    pub fn is_unified(self) -> bool {
        matches!(self, Self::Unified)
    }
    pub fn as_str(self) -> &'static str {
        if self.is_unified() {
            "unified"
        } else {
            "legacy"
        }
    }
    pub fn keyring_username(self) -> &'static str {
        if self.is_unified() {
            "antigravity-unified"
        } else {
            "antigravity"
        }
    }
    pub fn keyring_label(self) -> &'static str {
        if self.is_unified() {
            "Password for 'antigravity-unified' on 'gemini'"
        } else {
            "Password for 'antigravity' on 'gemini'"
        }
    }
    pub fn keyring_attributes(self) -> HashMap<&'static str, &'static str> {
        HashMap::from([("service", "gemini"), ("username", self.keyring_username())])
    }
}

pub fn resolve_flag_mode(flag_path: &Path, unverified_env: bool) -> CliResult<SlotMode> {
    match fs::symlink_metadata(flag_path) {
        Ok(m) if !m.file_type().is_symlink() && m.file_type().is_file() => Ok(SlotMode::Unified),
        Ok(_) => Err(CliError::data(format!(
            "Unified session flag '{}' must be a regular file, not a symlink or directory.",
            flag_path.display()
        ))),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Ok(SlotMode::Legacy)
        }
        Err(e) => {
            let msg = map_io_error(
                e,
                &format!(
                    "Cannot inspect unified session flag '{}'",
                    flag_path.display()
                ),
            )
            .message;
            Err(if unverified_env {
                CliError::env_not_ready("unified_flag_unverified", msg)
            } else {
                CliError::io("unified_flag_unverified", msg)
            })
        }
    }
}

pub fn resolve_keyring_flag_mode(paths: &HeadlessPaths) -> CliResult<SlotMode> {
    resolve_flag_mode(&paths.keyring_unified_flag_file(), true)
}

pub fn write_unified_flag(flag_path: &Path) -> CliResult<()> {
    if let Some(parent) = flag_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.exists())
    {
        ensure_private_dir(parent)?;
    }
    write_atomic_durable(flag_path, b"")
}

pub fn remove_unified_flag(flag_path: &Path) -> CliResult<bool> {
    remove_file_durable(flag_path, "unified session flag file")
}

fn slot_error_to_inspect_state(e: CliError) -> SlotInspectState {
    if e.is_code(crate::error::codes::AGY_UNINITIALIZED) {
        SlotInspectState::Uninitialized
    } else if e.is_code(crate::error::codes::DATA_ERROR) {
        SlotInspectState::Corrupt(e.message)
    } else {
        SlotInspectState::Unverified(e.message)
    }
}

fn file_unified_residue_present(paths: &HeadlessPaths) -> bool {
    !matches!(
        fs::symlink_metadata(paths.unified_slot_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR)
    )
}

/// Pure read-only file-slot inspection honoring upstream flag gating with zero cross-slot fallback.
pub fn inspect_file_slotted_state(paths: &HeadlessPaths) -> (SlotMode, SlotInspectState, bool) {
    if let Err(e) = FileSessionBackend::ensure_slot_dir_initialized(paths) {
        return (SlotMode::Legacy, slot_error_to_inspect_state(e), false);
    }
    let mode = match resolve_flag_mode(&paths.file_unified_flag_file(), false) {
        Ok(m) => m,
        Err(e) => return (SlotMode::Legacy, slot_error_to_inspect_state(e), false),
    };
    let desc = if mode.is_unified() {
        "Active unified session file"
    } else {
        "Active session file"
    };
    let residue = mode == SlotMode::Legacy && file_unified_residue_present(paths);
    let state = match read_regular_file_opt_bounded(
        &paths.slot_file_for_mode(mode),
        MAX_STORE_FILE_BYTES,
        desc,
    ) {
        Ok(Some(bytes)) => match parse_session_payload_bytes(&bytes) {
            Ok(parsed) => SlotInspectState::Present(parsed),
            Err(reason) => SlotInspectState::Corrupt(reason),
        },
        Ok(None) => SlotInspectState::AbsentInInitializedDir,
        Err(e) => slot_error_to_inspect_state(e),
    };
    (mode, state, residue)
}

/// Read raw bytes from the flag-gated active file slot (`legacy` or `unified`).
pub fn read_file_slotted_bytes(paths: &HeadlessPaths) -> CliResult<(SlotMode, Option<Vec<u8>>)> {
    FileSessionBackend::ensure_slot_dir_initialized(paths)?;
    let mode = resolve_flag_mode(&paths.file_unified_flag_file(), false)?;
    let desc = if mode.is_unified() {
        "Active unified session file"
    } else {
        "Active session file"
    };
    let bytes =
        read_regular_file_opt_bounded(&paths.slot_file_for_mode(mode), MAX_STORE_FILE_BYTES, desc)?;
    Ok((mode, bytes))
}

/// Atomically switch the file slot to `mode`, matching `agy 1.6.0` `slottedTokenStorage.SaveToken`.
pub fn write_file_slotted(paths: &HeadlessPaths, mode: SlotMode, payload: &str) -> CliResult<()> {
    FileSessionBackend::ensure_slot_dir_initialized(paths)?;
    match mode {
        SlotMode::Unified => {
            write_atomic_durable(&paths.unified_slot_file(), payload.as_bytes())?;
            write_unified_flag(&paths.file_unified_flag_file())
        }
        SlotMode::Legacy => {
            write_atomic_durable(&paths.active_slot_file, payload.as_bytes())?;
            let _ = remove_unified_flag(&paths.file_unified_flag_file())?;
            let _ = remove_file_durable(&paths.unified_slot_file(), "active unified session file")?;
            Ok(())
        }
    }
}

/// Clear both legacy & unified file slots and the file-mode unified session flag file.
pub fn remove_file_slotted_all(paths: &HeadlessPaths) -> CliResult<()> {
    let _ = remove_unified_flag(&paths.file_unified_flag_file())?;
    let _ = remove_file_durable(&paths.unified_slot_file(), "active unified session file")?;
    let _ = remove_file_durable(&paths.active_slot_file, "active session file")?;
    Ok(())
}

/// Default headless file session backend (`legacy` and `unified` flag-gated slots).
#[derive(Debug, Clone, Default)]
pub struct FileSessionBackend;

impl FileSessionBackend {
    pub(crate) fn ensure_slot_dir_initialized(paths: &HeadlessPaths) -> CliResult<()> {
        let slot_label = paths.slot_kind.display_name();
        match fs::symlink_metadata(&paths.active_slot_dir) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => Ok(()),
            Ok(_) => Err(CliError::data(format!(
                "The {slot_label} session directory '{}' must be a real directory, not a file or symlink.",
                paths.active_slot_dir.display()
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(CliError::env_not_ready(
                crate::error::codes::AGY_UNINITIALIZED,
                format!(
                    "No initialized {slot_label} session directory found at '{}'. Launch {} once to initialize its directory before switching accounts.",
                    paths.active_slot_dir.display(),
                    if paths.slot_kind.is_app() { "Antigravity App" } else { "`agy`" }
                ),
            )),
            Err(e) => Err(map_io_error(
                e,
                &format!(
                    "Cannot inspect {slot_label} session directory '{}'",
                    paths.active_slot_dir.display()
                ),
            )),
        }
    }

    pub fn read_initialized_slot_bytes(paths: &HeadlessPaths) -> CliResult<Option<Vec<u8>>> {
        Self::ensure_slot_dir_initialized(paths)?;
        read_regular_file_opt_bounded(
            &paths.active_slot_file,
            MAX_STORE_FILE_BYTES,
            "Active session file",
        )
    }
}

impl CredentialBackend for FileSessionBackend {
    fn name(&self) -> &'static str {
        "file"
    }
    fn uses_keyring(&self) -> bool {
        false
    }
    fn inspect_slot(&self, paths: &HeadlessPaths) -> SlotInspectState {
        inspect_file_slotted_state(paths).1
    }
    fn inspect_replicas(&self, paths: &HeadlessPaths) -> BackendReplicaInspection {
        let (file_mode, file, file_has_unified_residue) = inspect_file_slotted_state(paths);
        BackendReplicaInspection {
            backend_name: self.name(),
            uses_keyring: false,
            uses_file: true,
            keyring: None,
            keyring_mode: None,
            keyring_has_unified_residue: false,
            keyring_all_collections_uniform: true,
            file,
            file_mode,
            file_has_unified_residue,
        }
    }
    fn snapshot_replicas_before_write(
        &self,
        paths: &HeadlessPaths,
    ) -> CliResult<BackendPreWriteSnapshot> {
        let (file_mode, file_bytes) = read_file_slotted_bytes(paths)?;
        Ok(BackendPreWriteSnapshot {
            backend_name: self.name(),
            uses_keyring: false,
            uses_file: true,
            keyring_bytes: None,
            keyring_mode: None,
            keyring_uniform: true,
            file_bytes,
            file_mode,
        })
    }
    fn write_slot(&self, paths: &HeadlessPaths, payload: &str) -> CliResult<()> {
        write_file_slotted(paths, SlotMode::Legacy, payload)
    }
    fn write_slot_for_mode(
        &self,
        paths: &HeadlessPaths,
        mode: SlotMode,
        payload: &str,
    ) -> CliResult<()> {
        write_file_slotted(paths, mode, payload)
    }
    fn remove_slot(&self, paths: &HeadlessPaths) -> CliResult<()> {
        remove_file_slotted_all(paths)
    }
}

/// Read the local active credential payload following the active backend, slot, and flag-gated mode.
pub fn read_local_active_session_token(
    paths: &HeadlessPaths,
    backend: &dyn CredentialBackend,
) -> CliResult<(ExtractedSessionToken, &'static str)> {
    if backend.uses_keyring() {
        if let Some((kr_mode, bytes)) = backend.read_raw_keyring_secret_for_mode(paths)? {
            let mut extracted =
                extract_session_token_from_bytes(&bytes, "Linux Secret Service keyring")?;
            extracted.is_unified |= kr_mode.is_unified();
            return Ok((extracted, "secret_service_keyring"));
        }
        if !backend.uses_file() {
            return Err(CliError::not_found(
                "No Antigravity credential found in Linux Secret Service keyring. Sign in first, or use `--backend auto` / `--backend file` if your credential is stored in `~/.gemini/antigravity-cli/antigravity-oauth-token` (or `-unified`).",
            ));
        }
    }

    let file_mode = resolve_flag_mode(&paths.file_unified_flag_file(), false)?;
    let slot_file = paths.slot_file_for_mode(file_mode);
    let (source_desc, source_tag) = if paths.slot_kind.is_app() {
        ("Local Antigravity App session file", "app_session_file")
    } else {
        ("Local agy session file", "agy_session_file")
    };
    if let Some(bytes) =
        read_regular_file_opt_bounded(&slot_file, MAX_STORE_FILE_BYTES, source_desc)?
    {
        let mut extracted = extract_session_token_from_bytes(&bytes, source_desc)?;
        extracted.is_unified |= file_mode.is_unified();
        return Ok((extracted, source_tag));
    }

    if !paths.slot_kind.is_app()
        && !backend.uses_keyring()
        && detect_dbus_session_socket_warning().is_some()
    {
        return Err(CliError::not_found(format!(
            "No local agy credential file found at '{}'. Detected an active desktop D-Bus session: omit `--backend file` (or pass `--backend auto` / `--backend keyring`) so `--from-local` can read directly from the system keyring, or sign in via `agy-switch-cli auth login`.",
            slot_file.display()
        )));
    }
    let kind_label = if paths.slot_kind.is_app() {
        "Antigravity App"
    } else {
        "agy"
    };
    Err(CliError::not_found(format!(
        "No local {kind_label} credential found at '{}'. Sign in first or add an account via `agy-switch-cli auth login`.",
        slot_file.display()
    )))
}
