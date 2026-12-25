use std::path::PathBuf;

use windows::Win32::System::Services::{
    SERVICE_AUTO_START, SERVICE_DEMAND_START, SERVICE_DISABLED,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
};

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub application: PathBuf,
    pub app_directory: Option<PathBuf>,
    pub app_parameters: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub start_type: ServiceStartType,
    pub object_name: Option<String>,
    pub dependencies: Vec<String>,
    pub app_priority: ProcessPriority,
    pub app_affinity: Option<String>,
    pub app_no_console: bool,
    pub app_stop_method_skip: u32,
    pub app_stop_method_console: u32,
    pub app_stop_method_window: u32,
    pub app_stop_method_threads: u32,
    pub app_throttle: u32,
    pub app_exit_default: ExitAction,
    pub app_restart_delay: u32,
    pub app_stdout: Option<PathBuf>,
    pub app_stderr: Option<PathBuf>,
    pub app_stdin: Option<PathBuf>,
    pub app_rotate_files: bool,
    pub app_rotate_online: bool,
    pub app_rotate_seconds: u32,
    pub app_rotate_bytes: u64,
    pub app_environment: Vec<String>,
    pub app_environment_extra: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStartType {
    Auto,
    Manual,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPriority {
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitAction {
    Restart,
    Ignore,
    Exit,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            application: PathBuf::new(),
            app_directory: None,
            app_parameters: None,
            display_name: None,
            description: None,
            start_type: ServiceStartType::Auto,
            object_name: None,
            dependencies: Vec::new(),
            app_priority: ProcessPriority::Normal,
            app_affinity: None,
            app_no_console: false,
            app_stop_method_skip: 0,
            app_stop_method_console: 1500,
            app_stop_method_window: 1500,
            app_stop_method_threads: 1500,
            app_throttle: 1500,
            app_exit_default: ExitAction::Restart,
            app_restart_delay: 0,
            app_stdout: None,
            app_stderr: None,
            app_stdin: None,
            app_rotate_files: false,
            app_rotate_online: false,
            app_rotate_seconds: 86_400,
            app_rotate_bytes: 1_048_576,
            app_environment: Vec::new(),
            app_environment_extra: Vec::new(),
        }
    }
}

impl ServiceStartType {
    #[must_use]
    pub fn to_windows_value(self) -> u32 {
        match self {
            Self::Auto => SERVICE_AUTO_START.0,
            Self::Manual => SERVICE_DEMAND_START.0,
            Self::Disabled => SERVICE_DISABLED.0,
        }
    }

    #[must_use]
    pub fn from_windows_value(value: u32) -> Option<Self> {
        match value {
            x if x == SERVICE_AUTO_START.0 => Some(Self::Auto),
            x if x == SERVICE_DEMAND_START.0 => Some(Self::Manual),
            x if x == SERVICE_DISABLED.0 => Some(Self::Disabled),
            _ => None,
        }
    }

    #[must_use]
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "AUTO" | "SERVICE_AUTO_START" => Some(Self::Auto),
            "MANUAL" | "DEMAND" | "SERVICE_DEMAND_START" => Some(Self::Manual),
            "DISABLED" | "SERVICE_DISABLED" => Some(Self::Disabled),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_cli_value(self) -> &'static str {
        match self {
            Self::Auto => "SERVICE_AUTO_START",
            Self::Manual => "SERVICE_DEMAND_START",
            Self::Disabled => "SERVICE_DISABLED",
        }
    }
}

impl ProcessPriority {
    #[must_use]
    pub fn to_windows_value(self) -> u32 {
        match self {
            Self::Realtime => REALTIME_PRIORITY_CLASS.0,
            Self::High => HIGH_PRIORITY_CLASS.0,
            Self::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS.0,
            Self::Normal => NORMAL_PRIORITY_CLASS.0,
            Self::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS.0,
            Self::Idle => IDLE_PRIORITY_CLASS.0,
        }
    }

    #[must_use]
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "REALTIME" | "REALTIME_PRIORITY_CLASS" => Some(Self::Realtime),
            "HIGH" | "HIGH_PRIORITY_CLASS" => Some(Self::High),
            "ABOVENORMAL" | "ABOVE_NORMAL_PRIORITY_CLASS" => Some(Self::AboveNormal),
            "NORMAL" | "NORMAL_PRIORITY_CLASS" => Some(Self::Normal),
            "BELOWNORMAL" | "BELOW_NORMAL_PRIORITY_CLASS" => Some(Self::BelowNormal),
            "IDLE" | "IDLE_PRIORITY_CLASS" => Some(Self::Idle),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_windows_value(value: u32) -> Self {
        match value {
            x if x == REALTIME_PRIORITY_CLASS.0 => Self::Realtime,
            x if x == HIGH_PRIORITY_CLASS.0 => Self::High,
            x if x == ABOVE_NORMAL_PRIORITY_CLASS.0 => Self::AboveNormal,
            x if x == BELOW_NORMAL_PRIORITY_CLASS.0 => Self::BelowNormal,
            x if x == IDLE_PRIORITY_CLASS.0 => Self::Idle,
            _ => Self::Normal,
        }
    }

    #[must_use]
    pub fn as_cli_value(self) -> &'static str {
        match self {
            Self::Realtime => "REALTIME_PRIORITY_CLASS",
            Self::High => "HIGH_PRIORITY_CLASS",
            Self::AboveNormal => "ABOVE_NORMAL_PRIORITY_CLASS",
            Self::Normal => "NORMAL_PRIORITY_CLASS",
            Self::BelowNormal => "BELOW_NORMAL_PRIORITY_CLASS",
            Self::Idle => "IDLE_PRIORITY_CLASS",
        }
    }
}

impl ExitAction {
    #[must_use]
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "RESTART" => Some(Self::Restart),
            "IGNORE" => Some(Self::Ignore),
            "EXIT" => Some(Self::Exit),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_registry_value(self) -> &'static str {
        match self {
            Self::Restart => "Restart",
            Self::Ignore => "Ignore",
            Self::Exit => "Exit",
        }
    }
}

/// Error returned when a CPU affinity specification cannot be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AffinityParseError;

/// Parses a CPU affinity specification such as `"0,2,4-7"` or `"All"`.
///
/// Returns `Ok(None)` when all CPUs should be used (`""` or `"All"`),
/// `Ok(Some(mask))` for a valid non-zero bitmask, or `Err(AffinityParseError)` on syntax/range error.
pub fn parse_affinity_spec(spec: &str) -> Result<Option<usize>, AffinityParseError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(None);
    }

    let max_bit = (usize::BITS - 1) as usize;
    let mut mask = 0usize;

    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(AffinityParseError);
        }
        if let Some((start_str, end_str)) = part.split_once('-') {
            let start: usize = start_str.trim().parse().map_err(|_| AffinityParseError)?;
            let end: usize = end_str.trim().parse().map_err(|_| AffinityParseError)?;
            if start > end || end > max_bit {
                return Err(AffinityParseError);
            }
            for cpu in start..=end {
                mask |= 1usize << cpu;
            }
        } else {
            let cpu: usize = part.parse().map_err(|_| AffinityParseError)?;
            if cpu > max_bit {
                return Err(AffinityParseError);
            }
            mask |= 1usize << cpu;
        }
    }

    if mask == 0 {
        return Err(AffinityParseError);
    }
    Ok(Some(mask))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_affinity_accepts_all_and_ranges() {
        assert_eq!(parse_affinity_spec(""), Ok(None));
        assert_eq!(parse_affinity_spec("All"), Ok(None));
        assert_eq!(parse_affinity_spec("0"), Ok(Some(0b1)));
        assert_eq!(parse_affinity_spec("0,2"), Ok(Some(0b101)));
        assert_eq!(parse_affinity_spec("1-3, 5"), Ok(Some(0b10_1110)));
    }

    #[test]
    fn parse_affinity_rejects_invalid_specs() {
        assert!(parse_affinity_spec("3-1").is_err());
        assert!(parse_affinity_spec("999").is_err());
        assert!(parse_affinity_spec("0,,1").is_err());
        assert!(parse_affinity_spec("abc").is_err());
    }
}
