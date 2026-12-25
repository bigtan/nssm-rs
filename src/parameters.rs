use std::path::PathBuf;

use crate::config::{
    ExitAction, ProcessPriority, ServiceConfig, ServiceStartType, parse_affinity_spec,
};
use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceParameter {
    Application,
    AppDirectory,
    AppParameters,
    DisplayName,
    Description,
    Start,
    ObjectName,
    DependOnService,
    AppPriority,
    AppAffinity,
    AppNoConsole,
    AppThrottle,
    AppStdout,
    AppStderr,
    AppStdin,
    AppRotateFiles,
    AppRotateOnline,
    AppRotateSeconds,
    AppRotateBytes,
    AppStopMethod,
    AppStopMethodConsole,
    AppStopMethodWindow,
    AppStopMethodThreads,
    AppRestartDelay,
    AppExitAction,
    AppEnvironment,
    AppEnvironmentExtra,
}

impl ServiceParameter {
    pub fn parse(parameter: &str) -> AppResult<Self> {
        match parameter.to_uppercase().as_str() {
            "APPLICATION" => Ok(Self::Application),
            "APPDIRECTORY" => Ok(Self::AppDirectory),
            "APPPARAMETERS" => Ok(Self::AppParameters),
            "DISPLAYNAME" => Ok(Self::DisplayName),
            "DESCRIPTION" => Ok(Self::Description),
            "START" => Ok(Self::Start),
            "OBJECTNAME" => Ok(Self::ObjectName),
            "DEPENDONSERVICE" => Ok(Self::DependOnService),
            "APPPRIORITY" => Ok(Self::AppPriority),
            "APPAFFINITY" => Ok(Self::AppAffinity),
            "APPNOCONSOLE" => Ok(Self::AppNoConsole),
            "APPTHROTTLE" => Ok(Self::AppThrottle),
            "APPSTDOUT" => Ok(Self::AppStdout),
            "APPSTDERR" => Ok(Self::AppStderr),
            "APPSTDIN" => Ok(Self::AppStdin),
            "APPROTATEFILES" => Ok(Self::AppRotateFiles),
            "APPROTATEONLINE" => Ok(Self::AppRotateOnline),
            "APPROTATESECONDS" => Ok(Self::AppRotateSeconds),
            "APPROTATEBYTES" => Ok(Self::AppRotateBytes),
            "APPSTOPMETHOD" | "APPSTOPMETHODSKIP" => Ok(Self::AppStopMethod),
            "APPSTOPMETHOD_CONSOLE" | "APPSTOPMETHODCONSOLE" => Ok(Self::AppStopMethodConsole),
            "APPSTOPMETHOD_WINDOW" | "APPSTOPMETHODWINDOW" => Ok(Self::AppStopMethodWindow),
            "APPSTOPMETHOD_THREADS" | "APPSTOPMETHODTHREADS" => Ok(Self::AppStopMethodThreads),
            "APPRESTARTDELAY" => Ok(Self::AppRestartDelay),
            "APPEXITACTION" | "APPEXITDEFAULT" => Ok(Self::AppExitAction),
            "APPENVIRONMENT" => Ok(Self::AppEnvironment),
            "APPENVIRONMENTEXTRA" => Ok(Self::AppEnvironmentExtra),
            _ => Err(AppError::UnknownParameter(parameter.to_string())),
        }
    }

    #[must_use]
    pub fn default_value(self) -> String {
        match self {
            Self::Application
            | Self::AppDirectory
            | Self::AppParameters
            | Self::DisplayName
            | Self::Description
            | Self::DependOnService
            | Self::AppAffinity
            | Self::AppStdout
            | Self::AppStderr
            | Self::AppStdin
            | Self::AppEnvironment
            | Self::AppEnvironmentExtra => String::new(),
            Self::ObjectName => "LocalSystem".to_string(),
            Self::Start => "SERVICE_AUTO_START".to_string(),
            Self::AppPriority => "NORMAL_PRIORITY_CLASS".to_string(),
            Self::AppNoConsole
            | Self::AppRotateFiles
            | Self::AppRotateOnline
            | Self::AppStopMethod
            | Self::AppRestartDelay => "0".to_string(),
            Self::AppRotateSeconds => "86400".to_string(),
            Self::AppRotateBytes => "1048576".to_string(),
            Self::AppThrottle
            | Self::AppStopMethodConsole
            | Self::AppStopMethodWindow
            | Self::AppStopMethodThreads => "1500".to_string(),
            Self::AppExitAction => "Restart".to_string(),
        }
    }

    #[must_use]
    pub fn is_sensitive(self) -> bool {
        matches!(
            self,
            Self::ObjectName | Self::AppEnvironment | Self::AppEnvironmentExtra
        )
    }

    pub fn apply(self, config: &mut ServiceConfig, value: &str) -> AppResult<()> {
        match self {
            Self::Application => {
                if value.is_empty() {
                    return Err(AppError::InvalidParameterValue {
                        parameter: self.as_str().to_string(),
                        value: value.to_string(),
                    });
                }
                config.application = PathBuf::from(value);
            }
            Self::AppDirectory => {
                config.app_directory = empty_to_none_path(value);
            }
            Self::AppParameters => {
                config.app_parameters = empty_to_none_string(value);
            }
            Self::DisplayName => {
                config.display_name = empty_to_none_string(value);
            }
            Self::Description => {
                config.description = empty_to_none_string(value);
            }
            Self::Start => {
                config.start_type = ServiceStartType::parse_str(value).ok_or_else(|| {
                    AppError::InvalidParameterValue {
                        parameter: self.as_str().to_string(),
                        value: value.to_string(),
                    }
                })?;
            }
            Self::ObjectName => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("localsystem") {
                    config.object_name = None;
                } else {
                    config.object_name = Some(trimmed.to_string());
                }
            }
            Self::DependOnService => {
                config.dependencies = value
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            Self::AppPriority => {
                config.app_priority = ProcessPriority::parse_str(value).ok_or_else(|| {
                    AppError::InvalidParameterValue {
                        parameter: self.as_str().to_string(),
                        value: value.to_string(),
                    }
                })?;
            }
            Self::AppAffinity => match parse_affinity_spec(value) {
                Ok(None) => config.app_affinity = None,
                Ok(Some(_)) => config.app_affinity = Some(value.trim().to_string()),
                Err(_) => {
                    return Err(AppError::InvalidParameterValue {
                        parameter: self.as_str().to_string(),
                        value: value.to_string(),
                    });
                }
            },
            Self::AppNoConsole => {
                config.app_no_console = parse_bool_flag(self, value)?;
            }
            Self::AppThrottle => {
                config.app_throttle = parse_u32(self, value)?;
            }
            Self::AppStdout => {
                config.app_stdout = empty_to_none_path(value);
            }
            Self::AppStderr => {
                config.app_stderr = empty_to_none_path(value);
            }
            Self::AppStdin => {
                config.app_stdin = empty_to_none_path(value);
            }
            Self::AppRotateFiles => {
                config.app_rotate_files = parse_bool_flag(self, value)?;
            }
            Self::AppRotateOnline => {
                config.app_rotate_online = parse_bool_flag(self, value)?;
            }
            Self::AppRotateSeconds => {
                config.app_rotate_seconds = parse_u32(self, value)?;
            }
            Self::AppRotateBytes => {
                config.app_rotate_bytes = parse_u64(self, value)?;
            }
            Self::AppStopMethod => {
                config.app_stop_method_skip = parse_u32(self, value)?;
            }
            Self::AppStopMethodConsole => {
                config.app_stop_method_console = parse_u32(self, value)?;
            }
            Self::AppStopMethodWindow => {
                config.app_stop_method_window = parse_u32(self, value)?;
            }
            Self::AppStopMethodThreads => {
                config.app_stop_method_threads = parse_u32(self, value)?;
            }
            Self::AppRestartDelay => {
                config.app_restart_delay = parse_u32(self, value)?;
            }
            Self::AppExitAction => {
                config.app_exit_default = ExitAction::parse_str(value).ok_or_else(|| {
                    AppError::InvalidParameterValue {
                        parameter: self.as_str().to_string(),
                        value: value.to_string(),
                    }
                })?;
            }
            Self::AppEnvironment => {
                config.app_environment = parse_env_entries(self, value.lines())?;
            }
            Self::AppEnvironmentExtra => {
                config.app_environment_extra = parse_env_entries(self, value.lines())?;
            }
        }

        Ok(())
    }

    #[must_use]
    pub fn read(self, config: &ServiceConfig) -> String {
        match self {
            Self::Application => config.application.to_string_lossy().into_owned(),
            Self::AppDirectory => config
                .app_directory
                .as_ref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            Self::AppParameters => config.app_parameters.clone().unwrap_or_default(),
            Self::DisplayName => config.display_name.clone().unwrap_or_default(),
            Self::Description => config.description.clone().unwrap_or_default(),
            Self::Start => config.start_type.as_cli_value().to_string(),
            Self::ObjectName => config
                .object_name
                .clone()
                .unwrap_or_else(|| "LocalSystem".to_string()),
            Self::DependOnService => config.dependencies.join("\n"),
            Self::AppPriority => config.app_priority.as_cli_value().to_string(),
            Self::AppAffinity => config.app_affinity.clone().unwrap_or_default(),
            Self::AppNoConsole => bool_to_flag(config.app_no_console),
            Self::AppThrottle => config.app_throttle.to_string(),
            Self::AppStdout => config
                .app_stdout
                .as_ref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            Self::AppStderr => config
                .app_stderr
                .as_ref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            Self::AppStdin => config
                .app_stdin
                .as_ref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            Self::AppRotateFiles => bool_to_flag(config.app_rotate_files),
            Self::AppRotateOnline => bool_to_flag(config.app_rotate_online),
            Self::AppRotateSeconds => config.app_rotate_seconds.to_string(),
            Self::AppRotateBytes => config.app_rotate_bytes.to_string(),
            Self::AppStopMethod => config.app_stop_method_skip.to_string(),
            Self::AppStopMethodConsole => config.app_stop_method_console.to_string(),
            Self::AppStopMethodWindow => config.app_stop_method_window.to_string(),
            Self::AppStopMethodThreads => config.app_stop_method_threads.to_string(),
            Self::AppRestartDelay => config.app_restart_delay.to_string(),
            Self::AppExitAction => config.app_exit_default.as_registry_value().to_string(),
            Self::AppEnvironment => config.app_environment.join("\n"),
            Self::AppEnvironmentExtra => config.app_environment_extra.join("\n"),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Application => "APPLICATION",
            Self::AppDirectory => "APPDIRECTORY",
            Self::AppParameters => "APPPARAMETERS",
            Self::DisplayName => "DISPLAYNAME",
            Self::Description => "DESCRIPTION",
            Self::Start => "START",
            Self::ObjectName => "OBJECTNAME",
            Self::DependOnService => "DEPENDONSERVICE",
            Self::AppPriority => "APPPRIORITY",
            Self::AppAffinity => "APPAFFINITY",
            Self::AppNoConsole => "APPNOCONSOLE",
            Self::AppThrottle => "APPTHROTTLE",
            Self::AppStdout => "APPSTDOUT",
            Self::AppStderr => "APPSTDERR",
            Self::AppStdin => "APPSTDIN",
            Self::AppRotateFiles => "APPROTATEFILES",
            Self::AppRotateOnline => "APPROTATEONLINE",
            Self::AppRotateSeconds => "APPROTATESECONDS",
            Self::AppRotateBytes => "APPROTATEBYTES",
            Self::AppStopMethod => "APPSTOPMETHOD",
            Self::AppStopMethodConsole => "APPSTOPMETHOD_CONSOLE",
            Self::AppStopMethodWindow => "APPSTOPMETHOD_WINDOW",
            Self::AppStopMethodThreads => "APPSTOPMETHOD_THREADS",
            Self::AppRestartDelay => "APPRESTARTDELAY",
            Self::AppExitAction => "APPEXITACTION",
            Self::AppEnvironment => "APPENVIRONMENT",
            Self::AppEnvironmentExtra => "APPENVIRONMENTEXTRA",
        }
    }
}

pub fn parse_env_entries<'a, I>(parameter: ServiceParameter, entries: I) -> AppResult<Vec<String>>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut parsed = Vec::new();
    for entry in entries {
        if entry.is_empty() {
            continue;
        }
        let Some((key, _)) = entry.split_once('=') else {
            return Err(AppError::InvalidParameterValue {
                parameter: parameter.as_str().to_string(),
                value: entry.to_string(),
            });
        };
        if key.trim().is_empty() {
            return Err(AppError::InvalidParameterValue {
                parameter: parameter.as_str().to_string(),
                value: entry.to_string(),
            });
        }
        parsed.push(entry.to_string());
    }
    Ok(parsed)
}

fn parse_bool_flag(parameter: ServiceParameter, value: &str) -> AppResult<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "no" => Ok(false),
        "1" | "true" | "yes" => Ok(true),
        _ => Err(AppError::InvalidParameterValue {
            parameter: parameter.as_str().to_string(),
            value: value.to_string(),
        }),
    }
}

fn parse_u32(parameter: ServiceParameter, value: &str) -> AppResult<u32> {
    value.parse().map_err(|_| AppError::InvalidParameterValue {
        parameter: parameter.as_str().to_string(),
        value: value.to_string(),
    })
}

fn parse_u64(parameter: ServiceParameter, value: &str) -> AppResult<u64> {
    value.parse().map_err(|_| AppError::InvalidParameterValue {
        parameter: parameter.as_str().to_string(),
        value: value.to_string(),
    })
}

fn empty_to_none_string(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn empty_to_none_path(value: &str) -> Option<PathBuf> {
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

fn bool_to_flag(value: bool) -> String {
    if value { "1" } else { "0" }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_is_case_insensitive() {
        assert_eq!(
            ServiceParameter::parse("application").unwrap(),
            ServiceParameter::Application
        );
        assert_eq!(
            ServiceParameter::parse("AppExitAction").unwrap(),
            ServiceParameter::AppExitAction
        );
        assert_eq!(
            ServiceParameter::parse("approtatebytes").unwrap(),
            ServiceParameter::AppRotateBytes
        );
    }

    #[test]
    fn parse_rejects_unknown_parameter() {
        assert!(matches!(
            ServiceParameter::parse("NoSuchParameter"),
            Err(AppError::UnknownParameter(_))
        ));
    }

    #[test]
    fn apply_then_read_round_trips() {
        let mut config = ServiceConfig::default();

        for (parameter, value) in [
            (ServiceParameter::Application, r"C:\app.exe"),
            (ServiceParameter::AppParameters, "--port 80"),
            (ServiceParameter::AppThrottle, "3000"),
            (ServiceParameter::AppExitAction, "Ignore"),
            (ServiceParameter::AppNoConsole, "1"),
            (ServiceParameter::AppStdout, r"C:\logs\out.log"),
            (ServiceParameter::AppRotateFiles, "1"),
            (ServiceParameter::AppRotateOnline, "1"),
            (ServiceParameter::AppRotateSeconds, "3600"),
            (ServiceParameter::AppRotateBytes, "5368709120"),
            (ServiceParameter::AppAffinity, "0,2-3"),
            (ServiceParameter::ObjectName, r"NT AUTHORITY\LocalService"),
            (ServiceParameter::DependOnService, "Tcpip\nAfd"),
            (ServiceParameter::AppEnvironment, "ONLY_KEY=1"),
        ] {
            parameter.apply(&mut config, value).unwrap();
            assert_eq!(parameter.read(&config), value, "{}", parameter.as_str());
        }
    }

    #[test]
    fn apply_rejects_empty_application() {
        let mut config = ServiceConfig::default();
        assert!(matches!(
            ServiceParameter::Application.apply(&mut config, ""),
            Err(AppError::InvalidParameterValue { .. })
        ));
    }

    #[test]
    fn apply_rejects_invalid_values() {
        let mut config = ServiceConfig::default();
        assert!(
            ServiceParameter::Start
                .apply(&mut config, "SOMETIMES")
                .is_err()
        );
        assert!(
            ServiceParameter::AppThrottle
                .apply(&mut config, "abc")
                .is_err()
        );
        assert!(
            ServiceParameter::AppExitAction
                .apply(&mut config, "Reboot")
                .is_err()
        );
        assert!(
            ServiceParameter::AppPriority
                .apply(&mut config, "TURBO")
                .is_err()
        );
        assert!(
            ServiceParameter::AppNoConsole
                .apply(&mut config, "banana")
                .is_err()
        );
        assert!(
            ServiceParameter::AppAffinity
                .apply(&mut config, "9-1")
                .is_err()
        );
        assert!(
            ServiceParameter::AppEnvironmentExtra
                .apply(&mut config, "=missing_key")
                .is_err()
        );
    }

    #[test]
    fn environment_extra_round_trips_through_lines() {
        let mut config = ServiceConfig::default();
        ServiceParameter::AppEnvironmentExtra
            .apply(&mut config, "A=1\nB=two words")
            .unwrap();
        assert_eq!(config.app_environment_extra, vec!["A=1", "B=two words"]);
        assert_eq!(
            ServiceParameter::AppEnvironmentExtra.read(&config),
            "A=1\nB=two words"
        );
    }

    #[test]
    fn start_default_matches_install_default() {
        let default = ServiceParameter::Start.default_value();
        assert_eq!(
            ServiceStartType::parse_str(&default),
            Some(ServiceStartType::Auto)
        );
    }
}
