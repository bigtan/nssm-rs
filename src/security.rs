//! Security helpers for service name validation, DACL hardening, reparse-point
//! mitigation, secret redaction, and safe log rotation.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use log::warn;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
    WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileAttributesW,
    GetFileInformationByHandle, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, PCWSTR};

use crate::error::{AppError, AppResult};
use crate::parameters::ServiceParameter;
use crate::registry::to_wide;

/// Maximum size (5 MiB) of internal `%ProgramData%\nssm-rs\logs\<service>.log`
/// before rotating to `<service>.log.1`.
const INTERNAL_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Protected DACL granting Full Control to `LocalSystem` (SY) and Built-in
/// Administrators (BA), plus Modify access to `LocalService` (LS) and
/// `NetworkService` (NS). Standard interactive users cannot write or plant links.
const HARDENED_LOG_DIR_SDDL: &str =
    "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;LS)(A;OICI;0x1301bf;;;NS)";

/// Validates a Windows service name against path-traversal, slash, length, and
/// control-character hazards before SCM or registry calls.
pub fn validate_service_name(service_name: &str) -> AppResult<()> {
    if service_name.is_empty()
        || service_name == "."
        || service_name == ".."
        || service_name.encode_utf16().count() > 256
        || service_name
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch <= '\x1F')
    {
        return Err(AppError::InvalidServiceName(service_name.to_string()));
    }
    Ok(())
}

/// Sanitizes a service name into a safe Windows log file stem, neutralizing
/// special characters, trailing dots/spaces, and reserved DOS device names.
#[must_use]
pub fn sanitize_log_filename(service_name: &str) -> String {
    let mut sanitized: String = service_name
        .chars()
        .map(|ch| {
            if ch <= '\x1F' || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .collect();

    while sanitized.ends_with(['.', ' ']) {
        sanitized.pop();
    }
    if sanitized.is_empty() {
        sanitized.push('_');
    }

    let stem = sanitized
        .split('.')
        .next()
        .unwrap_or(&sanitized)
        .to_ascii_uppercase();
    if is_reserved_dos_device(&stem) {
        format!("_{sanitized}")
    } else {
        sanitized
    }
}

fn is_reserved_dos_device(upper_stem: &str) -> bool {
    matches!(
        upper_stem,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Redacts sensitive parameter values (environment variables, service account
/// passwords) for safe operational logging.
#[must_use]
pub fn redact_parameter_for_log(parameter: ServiceParameter, values: &[String]) -> String {
    if !parameter.is_sensitive() {
        return values.join(" ");
    }

    match parameter {
        ServiceParameter::AppEnvironment | ServiceParameter::AppEnvironmentExtra => values
            .iter()
            .map(|entry| match entry.split_once('=') {
                Some((key, _)) if !key.is_empty() => format!("{key}=<redacted>"),
                _ if entry.is_empty() => String::new(),
                _ => "<redacted>".to_string(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        ServiceParameter::ObjectName => match values {
            [] => String::new(),
            [account] => account.clone(),
            [account, ..] => format!("{account} <password-redacted>"),
        },
        _ => values.join(" "),
    }
}

/// Warns when installing a `LocalSystem` service whose executable resides in a
/// volatile or user-profile path where non-admin write access could enable EoP.
pub fn warn_if_weak_binary_path(path: &Path, label: &str) {
    let normalized = path.to_string_lossy().to_ascii_lowercase();
    for env_key in ["TEMP", "TMP", "USERPROFILE", "PUBLIC"] {
        if let Some(root) = std::env::var_os(env_key) {
            let root_norm = PathBuf::from(root).to_string_lossy().to_ascii_lowercase();
            if !root_norm.is_empty() && normalized.starts_with(&root_norm) {
                warn!(
                    "Security notice: {label} '{}' resides under %{env_key}%. Running a LocalSystem \
                     service from a user-writable directory allows privilege escalation; move the \
                     binary to a protected path (e.g. C:\\Program Files) or set ObjectName to a \
                     least-privilege account.",
                    path.display()
                );
                return;
            }
        }
    }
}

/// Ensures `%ProgramData%\nssm-rs\logs` exists with a hardened DACL, is not a
/// junction/symlink, and was not pre-created by an unprivileged user.
pub fn ensure_secure_service_log_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    ensure_not_reparse_point(&base)?;

    let app_dir = base.join("nssm-rs");
    create_or_verify_hardened_dir(&app_dir)?;

    let logs_dir = app_dir.join("logs");
    create_or_verify_hardened_dir(&logs_dir)?;

    Ok(logs_dir)
}

/// Opens `%ProgramData%\nssm-rs\logs\<service>.log` safely (with DACL check,
/// symlink rejection, and automatic 5 MiB rotation).
#[must_use]
pub fn open_service_log_file(service_name: &str) -> Option<File> {
    let dir = ensure_secure_service_log_dir().ok()?;
    let sanitized = sanitize_log_filename(service_name);
    let log_path = dir.join(format!("{sanitized}.log"));

    rotate_internal_log_if_needed(&log_path);
    open_append_no_reparse(&log_path).ok()
}

fn rotate_internal_log_if_needed(log_path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(log_path) else {
        return;
    };
    if meta.file_type().is_symlink() || meta.len() < INTERNAL_LOG_MAX_BYTES {
        return;
    }
    let backup = log_path.with_extension("log.1");
    if std::fs::symlink_metadata(&backup).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::rename(log_path, &backup);
}

/// Opens a file for appending with `FILE_SHARE_READ | FILE_SHARE_WRITE` while
/// refusing to follow symbolic links or NTFS reparse points.
pub fn open_append_no_reparse(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
        }
        ensure_not_reparse_point(parent)?;
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;

    verify_handle_not_reparse_point(&file)?;
    Ok(file)
}

/// Opens a file for reading while refusing to follow symbolic links or reparse points.
pub fn open_read_no_reparse(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;

    verify_handle_not_reparse_point(&file)?;
    Ok(file)
}

fn verify_handle_not_reparse_point(file: &File) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info)
            .map_err(io::Error::other)?;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Refusing to open symbolic link or reparse point",
        ));
    }
    Ok(())
}

pub fn ensure_not_reparse_point(path: &Path) -> io::Result<()> {
    let wide = to_wide(&path.to_string_lossy());
    let attrs = unsafe { GetFileAttributesW(PCWSTR::from_raw(wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Path '{}' is a symbolic link or reparse point",
                path.display()
            ),
        ));
    }
    Ok(())
}

struct SecurityDescriptorGuard(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptorGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

fn build_hardened_sd() -> io::Result<SecurityDescriptorGuard> {
    let sddl_wide = to_wide(HARDENED_LOG_DIR_SDDL);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR::from_raw(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &raw mut sd,
            None,
        )
        .map_err(io::Error::other)?;
    }
    Ok(SecurityDescriptorGuard(sd))
}

fn create_or_verify_hardened_dir(dir: &Path) -> io::Result<()> {
    let sd_guard = build_hardened_sd()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd_guard.0.0,
        bInheritHandle: BOOL(0),
    };
    let dir_wide = to_wide(&dir.to_string_lossy());

    let create_res =
        unsafe { CreateDirectoryW(PCWSTR::from_raw(dir_wide.as_ptr()), Some(&raw const sa)) };

    match create_res {
        Ok(()) => ensure_not_reparse_point(dir),
        Err(err) if err.code() == ERROR_ALREADY_EXISTS.to_hresult() => {
            ensure_not_reparse_point(dir)?;
            verify_and_harden_existing_dir(dir, &sd_guard)
        }
        Err(err) => Err(io::Error::from_raw_os_error(err.code().0 & 0xFFFF)),
    }
}

fn verify_and_harden_existing_dir(
    dir: &Path,
    sd_guard: &SecurityDescriptorGuard,
) -> io::Result<()> {
    let dir_wide = to_wide(&dir.to_string_lossy());
    let mut owner_sid = PSID::default();
    let mut existing_sd = PSECURITY_DESCRIPTOR::default();

    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR::from_raw(dir_wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&raw mut owner_sid),
            None,
            None,
            None,
            &raw mut existing_sd,
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(io::Error::from_raw_os_error(status.0 as i32));
    }
    let _existing_sd_guard = SecurityDescriptorGuard(existing_sd);

    let owned_by_trusted = unsafe {
        IsWellKnownSid(owner_sid, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(owner_sid, WinBuiltinAdministratorsSid).as_bool()
    };

    // If running as LocalSystem, reject directories pre-created by non-admin users.
    if is_current_process_system() && !owned_by_trusted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Refusing to use log directory '{}' owned by an unprivileged account",
                dir.display()
            ),
        ));
    }

    // Best-effort upgrade of the directory DACL when running with permission.
    if owned_by_trusted {
        let mut dacl_present = BOOL(0);
        let mut dacl_defaulted = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let ok = unsafe {
            GetSecurityDescriptorDacl(
                sd_guard.0,
                &raw mut dacl_present,
                &raw mut dacl,
                &raw mut dacl_defaulted,
            )
        };
        if ok.is_ok() && dacl_present.as_bool() {
            let mut mutable_name = dir_wide;
            unsafe {
                let _ = SetNamedSecurityInfoW(
                    windows::core::PWSTR::from_raw(mutable_name.as_mut_ptr()),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(dacl.cast_const()),
                    None,
                );
            }
        }
    }

    Ok(())
}

fn is_current_process_system() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token).is_err() {
            return false;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &raw mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return false;
        }
        let mut buffer = vec![0u64; needed.div_ceil(8) as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &raw mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return false;
        }
        let token_user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
        IsWellKnownSid(token_user.User.Sid, WinLocalSystemSid).as_bool()
    }
}

/// Rotates `path` prior to child launch if `rotate_files` is enabled and the
/// file satisfies size or age thresholds (or unconditionally when both
/// `rotate_bytes == 0` and `rotate_seconds == 0`).
pub fn rotate_file_before_launch(
    path: &Path,
    rotate_bytes: u64,
    rotate_seconds: u32,
) -> io::Result<Option<PathBuf>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Refusing to rotate symbolic link",
        ));
    }
    if meta.len() == 0 {
        return Ok(None);
    }

    let always_rotate = rotate_bytes == 0 && rotate_seconds == 0;
    let size_exceeded = rotate_bytes > 0 && meta.len() >= rotate_bytes;
    let age_exceeded = rotate_seconds > 0
        && meta
            .modified()
            .or_else(|_| meta.created())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= Duration::from_secs(u64::from(rotate_seconds)));

    if !always_rotate && !size_exceeded && !age_exceeded {
        return Ok(None);
    }

    rotate_existing_file(path).map(Some)
}

fn rotate_existing_file(path: &Path) -> io::Result<PathBuf> {
    let timestamp = chrono::Local::now().format("%Y%m%dT%H%M%S%.3f");
    let stem = path.file_stem().map_or_else(
        || "output".to_string(),
        |s| s.to_string_lossy().into_owned(),
    );
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    for suffix in 0..1000u32 {
        let candidate_name = if suffix == 0 {
            format!("{stem}-{timestamp}{ext}")
        } else {
            format!("{stem}-{timestamp}-{suffix}{ext}")
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() {
            std::fs::rename(path, &candidate)?;
            return Ok(candidate);
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not allocate unique rotated log filename",
    ))
}

/// Thread-safe writer supporting live (`AppRotateOnline=1`) size- and
/// time-based rotation without losing output or interleaving concurrent streams.
pub struct OnlineRotatingWriter {
    path: PathBuf,
    file: Option<File>,
    current_bytes: u64,
    opened_at: Instant,
    rotate_bytes: u64,
    rotate_seconds: u32,
}

impl OnlineRotatingWriter {
    pub fn open(path: PathBuf, rotate_bytes: u64, rotate_seconds: u32) -> io::Result<Self> {
        let _ = rotate_file_before_launch(&path, rotate_bytes, rotate_seconds)?;
        let file = open_append_no_reparse(&path)?;
        let current_bytes = file.metadata().map_or(0, |m| m.len());
        Ok(Self {
            path,
            file: Some(file),
            current_bytes,
            opened_at: Instant::now(),
            rotate_bytes,
            rotate_seconds,
        })
    }

    pub fn write_chunk(&mut self, chunk: &[u8]) -> io::Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }

        let size_trigger = self.rotate_bytes > 0
            && self.current_bytes > 0
            && self.current_bytes.saturating_add(chunk.len() as u64) > self.rotate_bytes;
        let time_trigger = self.rotate_seconds > 0
            && self.current_bytes > 0
            && self.opened_at.elapsed() >= Duration::from_secs(u64::from(self.rotate_seconds));

        if size_trigger || time_trigger {
            self.rotate_now()?;
        }

        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("Redirection file is closed"));
        };
        file.write_all(chunk)?;
        self.current_bytes = self.current_bytes.saturating_add(chunk.len() as u64);
        Ok(())
    }

    fn rotate_now(&mut self) -> io::Result<()> {
        // Close the open handle first so Windows permits renaming the file.
        self.file = None;
        if let Err(err) = rotate_existing_file(&self.path) {
            // Re-open the existing file so subsequent output isn't dropped if
            // another reader temporarily locked rename.
            self.file = Some(open_append_no_reparse(&self.path)?);
            warn!(
                "Online log rotation rename deferred for {:?}: {err}",
                self.path
            );
            return Ok(());
        }
        self.file = Some(open_append_no_reparse(&self.path)?);
        self.current_bytes = 0;
        self.opened_at = Instant::now();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_service_name_rejects_dangerous_inputs() {
        assert!(validate_service_name("Valid-Service_1").is_ok());
        assert!(validate_service_name("").is_err());
        assert!(validate_service_name(".").is_err());
        assert!(validate_service_name("..").is_err());
        assert!(validate_service_name(r"foo\bar").is_err());
        assert!(validate_service_name("foo/bar").is_err());
        assert!(validate_service_name("bad\0name").is_err());
    }

    #[test]
    fn sanitize_log_filename_handles_reserved_devices_and_dots() {
        assert_eq!(sanitize_log_filename("CON"), "_CON");
        assert_eq!(sanitize_log_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_log_filename("com1"), "_com1");
        assert_eq!(sanitize_log_filename(".."), "_");
        assert_eq!(sanitize_log_filename("my:svc*name"), "my_svc_name");
    }

    #[test]
    fn redact_parameter_masks_secrets() {
        assert_eq!(
            redact_parameter_for_log(
                ServiceParameter::AppEnvironmentExtra,
                &["API_KEY=supersecret".to_string(), "PORT=8080".to_string()]
            ),
            "API_KEY=<redacted> PORT=<redacted>"
        );
        assert_eq!(
            redact_parameter_for_log(
                ServiceParameter::ObjectName,
                &[r".\svc_user".to_string(), " hunter2 ".to_string()]
            ),
            r".\svc_user <password-redacted>"
        );
        assert_eq!(
            redact_parameter_for_log(ServiceParameter::AppThrottle, &["1500".to_string()]),
            "1500"
        );
    }

    #[test]
    fn online_rotating_writer_rotates_on_size_threshold() {
        let dir = std::env::temp_dir().join(format!("nssm_rs_rot_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("app.log");

        {
            let mut writer = OnlineRotatingWriter::open(log_path.clone(), 10, 0).unwrap();
            writer.write_chunk(b"123456").unwrap();
            writer.write_chunk(b"789012").unwrap();
        }

        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(files.len(), 2, "expected active log + 1 rotated archive");
        assert_eq!(std::fs::read(&log_path).unwrap(), b"789012");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
