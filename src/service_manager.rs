use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use log::{debug, info, warn};
use windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_SERVICE_NOT_ACTIVE,
    ERROR_SERVICE_SPECIFIC_ERROR,
};
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Registry::{KEY_READ, KEY_WRITE};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_TYPE,
    EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
    QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatus, SC_ENUM_PROCESS_INFO, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTINUE_PENDING,
    SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR, SERVICE_ERROR_NORMAL,
    SERVICE_NO_CHANGE, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING,
    SERVICE_START_TYPE, SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
    SERVICE_STOP, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_WIN32, SERVICE_WIN32_OWN_PROCESS,
    StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::cmdline::extract_executable_path;
use crate::config::{ExitAction, ProcessPriority, ServiceConfig, ServiceStartType};
use crate::error::{AppError, AppResult};
use crate::parameters::{ServiceParameter, parse_env_entries};
use crate::registry::{RegistryKey, decode_multi_sz, encode_multi_sz, to_wide};
use crate::security::{
    ensure_secure_service_log_dir, redact_parameter_for_log, validate_service_name,
    warn_if_weak_binary_path,
};

const SERVICES_ROOT: &str = "SYSTEM\\CurrentControlSet\\Services";
const PARAMETERS_SUBKEY: &str = "Parameters";

const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);

struct ScmServiceConfig {
    start_type: u32,
    binary_path: String,
    display_name: String,
    object_name: String,
    dependencies: Vec<String>,
}

/// Polls the service status using an adaptive `dwWaitHint`-derived interval
/// until it reaches `target`, fails during startup, or times out.
fn wait_for_service_state(
    service_handle: SC_HANDLE,
    target: SERVICE_STATUS_CURRENT_STATE,
    timeout: Duration,
) -> AppResult<()> {
    let start = std::time::Instant::now();
    loop {
        let mut status = SERVICE_STATUS::default();
        unsafe { QueryServiceStatus(service_handle, &raw mut status) }?;

        if status.dwCurrentState == target {
            return Ok(());
        }
        if target == SERVICE_RUNNING && status.dwCurrentState == SERVICE_STOPPED {
            let exit_code = if status.dwWin32ExitCode == ERROR_SERVICE_SPECIFIC_ERROR.0 {
                status.dwServiceSpecificExitCode
            } else {
                status.dwWin32ExitCode
            };
            return Err(AppError::Message(format!(
                "Service stopped during startup (exit code {exit_code})"
            )));
        }
        if start.elapsed() >= timeout {
            return Err(AppError::Message(format!(
                "Timed out waiting for service state {} (current state {})",
                target.0, status.dwCurrentState.0
            )));
        }

        let wait_ms = if status.dwWaitHint > 0 {
            u64::from(status.dwWaitHint / 10).clamp(100, 500)
        } else {
            200
        };
        thread::sleep(Duration::from_millis(wait_ms));
    }
}

pub struct ServiceManager {
    handle: SC_HANDLE,
}

impl ServiceManager {
    /// Connects to the SCM with the minimal rights needed for per-service operations.
    pub fn new() -> AppResult<Self> {
        Self::with_access(SC_MANAGER_CONNECT)
    }

    /// Connects with the additional right required by `CreateServiceW`.
    pub fn new_for_install() -> AppResult<Self> {
        Self::with_access(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)
    }

    /// Connects with service enumeration rights for `list`.
    pub fn new_for_list() -> AppResult<Self> {
        Self::with_access(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)
    }

    fn with_access(access: u32) -> AppResult<Self> {
        debug!("Creating new ServiceManager instance (access 0x{access:x})");
        let handle = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }?;
        Ok(Self { handle })
    }

    pub fn install_service(
        &self,
        service_name: &str,
        application: &Path,
        arguments: &[String],
    ) -> AppResult<()> {
        validate_service_name(service_name)?;
        info!("Creating service configuration for '{service_name}'");

        let application = std::path::absolute(application)?;
        if !application.is_file() {
            warn!(
                "Application '{}' does not exist (yet); the service will fail to start until it does",
                application.display()
            );
        }

        let config = ServiceConfig {
            app_directory: Some(
                application
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf(),
            ),
            app_parameters: (!arguments.is_empty())
                .then(|| crate::cmdline::join_arguments(arguments)),
            application,
            ..Default::default()
        };

        self.create_service(service_name, &config)
    }

    pub fn create_service(&self, service_name: &str, config: &ServiceConfig) -> AppResult<()> {
        validate_service_name(service_name)?;
        let nssm_path = std::env::current_exe()?;

        if config.object_name.is_none() {
            warn_if_weak_binary_path(&nssm_path, "nssm-rs executable");
            warn_if_weak_binary_path(&config.application, "target application");
        }

        // Pre-create %ProgramData%\nssm-rs\logs with hardened DACL while elevated.
        if let Err(err) = ensure_secure_service_log_dir() {
            warn!("Could not pre-initialize hardened service log directory: {err}");
        }

        let service_command = format!(
            "\"{}\" run {}",
            nssm_path.to_string_lossy(),
            crate::cmdline::quote_argument(service_name)
        );

        let service_name_wide = to_wide(service_name);
        let display_name = config.display_name.as_deref().unwrap_or(service_name);
        let display_name_wide = to_wide(display_name);
        let service_command_wide = to_wide(&service_command);

        let deps_wide =
            (!config.dependencies.is_empty()).then(|| encode_multi_sz(&config.dependencies));
        let deps_ptr = deps_wide
            .as_ref()
            .map_or(PCWSTR::null(), |w| PCWSTR::from_raw(w.as_ptr()));

        let account_wide = config.object_name.as_deref().map(to_wide);
        let account_ptr = account_wide
            .as_ref()
            .map_or(PCWSTR::null(), |w| PCWSTR::from_raw(w.as_ptr()));

        let service_handle = unsafe {
            CreateServiceW(
                self.handle,
                PCWSTR::from_raw(service_name_wide.as_ptr()),
                PCWSTR::from_raw(display_name_wide.as_ptr()),
                SERVICE_CHANGE_CONFIG | DELETE.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_START_TYPE(config.start_type.to_windows_value()),
                SERVICE_ERROR_NORMAL,
                PCWSTR::from_raw(service_command_wide.as_ptr()),
                PCWSTR::null(),
                None,
                deps_ptr,
                account_ptr,
                PCWSTR::null(),
            )
        }?;

        let post_setup: AppResult<()> = (|| {
            if let Some(description) = &config.description {
                set_handle_description(service_handle, description)?;
            }
            save_service_config(service_name, config)?;
            Ok(())
        })();

        if let Err(error) = post_setup {
            warn!(
                "Rolling back service '{service_name}' after post-creation setup failed: {error}"
            );
            unsafe {
                let _ = DeleteService(service_handle);
                let _ = CloseServiceHandle(service_handle);
            }
            let _ = RegistryKey::delete_tree_local_machine(&parameters_key_path(service_name));
            return Err(error);
        }

        unsafe {
            let _ = CloseServiceHandle(service_handle);
        }

        info!("Service '{service_name}' installed successfully");
        Ok(())
    }

    pub fn remove_service(&self, service_name: &str, confirm: bool) -> AppResult<()> {
        validate_service_name(service_name)?;
        if !confirm {
            if !std::io::stdin().is_terminal() {
                return Err(AppError::Message(
                    "Refusing to prompt for confirmation on non-interactive stdin; pass --confirm"
                        .to_string(),
                ));
            }
            println!("Are you sure you want to remove service '{service_name}'? (y/N)");
            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            if !input.trim().to_lowercase().starts_with('y') {
                info!("Service removal cancelled by user");
                return Ok(());
            }
        }

        if let Err(error) = self.stop_service(service_name) {
            warn!("Could not stop service before removal: {error}");
        }

        self.with_service_handle(service_name, DELETE.0, |service_handle| unsafe {
            DeleteService(service_handle)?;
            Ok(())
        })?;

        self.remove_service_config(service_name);
        info!("Service '{service_name}' removed successfully");
        Ok(())
    }

    pub fn start_service(&self, service_name: &str) -> AppResult<()> {
        validate_service_name(service_name)?;
        self.with_service_handle(
            service_name,
            SERVICE_START | SERVICE_QUERY_STATUS,
            |service_handle| {
                unsafe { StartServiceW(service_handle, None) }?;
                wait_for_service_state(service_handle, SERVICE_RUNNING, START_TIMEOUT)
            },
        )?;

        info!("Service '{service_name}' started successfully");
        Ok(())
    }

    pub fn stop_service(&self, service_name: &str) -> AppResult<()> {
        validate_service_name(service_name)?;
        let was_running = self.with_service_handle(
            service_name,
            SERVICE_STOP | SERVICE_QUERY_STATUS,
            |service_handle| {
                let mut status = SERVICE_STATUS::default();
                match unsafe {
                    ControlService(service_handle, SERVICE_CONTROL_STOP, &raw mut status)
                } {
                    Ok(()) => {}
                    Err(error) if error.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => {
                        return Ok(false);
                    }
                    Err(error) => return Err(error.into()),
                }
                wait_for_service_state(service_handle, SERVICE_STOPPED, STOP_TIMEOUT)?;
                Ok(true)
            },
        )?;

        if was_running {
            info!("Service '{service_name}' stopped successfully");
        } else {
            info!("Service '{service_name}' is not running");
        }
        Ok(())
    }

    pub fn restart_service(&self, service_name: &str) -> AppResult<()> {
        self.stop_service(service_name)?;
        self.start_service(service_name)
    }

    pub fn reset_service_parameter(&self, service_name: &str, parameter: &str) -> AppResult<()> {
        validate_service_name(service_name)?;
        let parameter = ServiceParameter::parse(parameter)?;
        if parameter == ServiceParameter::Application {
            return Err(AppError::Message(
                "APPLICATION cannot be reset to an empty value; set a new path instead".to_string(),
            ));
        }

        let default_value = if parameter == ServiceParameter::DisplayName {
            service_name.to_string()
        } else {
            parameter.default_value()
        };

        info!(
            "Resetting parameter '{}' for service '{}' to '{}'",
            parameter.as_str(),
            service_name,
            default_value
        );
        self.set_service_parameter(service_name, parameter.as_str(), &[default_value])
    }

    pub fn set_service_parameter(
        &self,
        service_name: &str,
        parameter: &str,
        values: &[String],
    ) -> AppResult<()> {
        validate_service_name(service_name)?;
        let parameter = ServiceParameter::parse(parameter)?;

        match parameter {
            ServiceParameter::Start => {
                let value = single_value(parameter, values)?;
                let start_type = ServiceStartType::parse_str(value).ok_or_else(|| {
                    AppError::InvalidParameterValue {
                        parameter: parameter.as_str().to_string(),
                        value: value.to_string(),
                    }
                })?;
                self.set_scm_start_type(service_name, start_type)?;
            }
            ServiceParameter::DisplayName => {
                let raw = single_value(parameter, values)?;
                let effective = if raw.is_empty() { service_name } else { raw };
                self.set_scm_display_name(service_name, effective)?;
            }
            ServiceParameter::Description => {
                self.set_scm_description(service_name, single_value(parameter, values)?)?;
            }
            ServiceParameter::ObjectName => {
                let (account, password) = match values {
                    [val] if val.trim().is_empty() || val.eq_ignore_ascii_case("localsystem") => {
                        ("LocalSystem", Some(""))
                    }
                    [account] => (account.trim(), None),
                    [account, password] => (account.trim(), Some(password.as_str())),
                    _ => {
                        return Err(AppError::Message(
                            "Parameter 'OBJECTNAME' expects '<account>' or '<account> <password>'"
                                .to_string(),
                        ));
                    }
                };
                self.set_scm_object_name(service_name, account, password)?;
            }
            ServiceParameter::DependOnService => {
                let deps: Vec<String> = match values {
                    [value] if value.trim().is_empty() => Vec::new(),
                    _ => {
                        let mut list = Vec::new();
                        for item in values {
                            for line in item.lines() {
                                let trimmed = line.trim();
                                if !trimmed.is_empty() {
                                    validate_service_name(trimmed)?;
                                    list.push(trimmed.to_string());
                                }
                            }
                        }
                        list
                    }
                };
                self.set_scm_dependencies(service_name, &deps)?;
            }
            ServiceParameter::AppEnvironment | ServiceParameter::AppEnvironmentExtra => {
                self.ensure_service_exists(service_name)?;
                let entries = match values {
                    [value] if value.is_empty() => Vec::new(),
                    _ => parse_env_entries(parameter, values.iter().map(String::as_str))?,
                };
                let mut config = self.load_service_config(service_name)?;
                if parameter == ServiceParameter::AppEnvironment {
                    config.app_environment = entries;
                } else {
                    config.app_environment_extra = entries;
                }
                self.save_service_config(service_name, &config)?;
            }
            ServiceParameter::AppParameters => {
                self.ensure_service_exists(service_name)?;
                let mut config = self.load_service_config(service_name)?;
                match values {
                    [value] if value.is_empty() => {
                        config.app_parameters = None;
                    }
                    _ => {
                        let joined = crate::cmdline::join_arguments(values);
                        parameter.apply(&mut config, &joined)?;
                    }
                }
                self.save_service_config(service_name, &config)?;
            }
            _ => {
                self.ensure_service_exists(service_name)?;
                let value = single_value(parameter, values)?;
                let mut config = self.load_service_config(service_name)?;
                parameter.apply(&mut config, value)?;
                self.save_service_config(service_name, &config)?;
            }
        }

        info!(
            "Parameter '{}' set to '{}' for service '{}'",
            parameter.as_str(),
            redact_parameter_for_log(parameter, values),
            service_name
        );
        Ok(())
    }

    pub fn get_service_parameter(&self, service_name: &str, parameter: &str) -> AppResult<String> {
        validate_service_name(service_name)?;
        let parameter = ServiceParameter::parse(parameter)?;
        let value = match parameter {
            ServiceParameter::Start => {
                let scm = self.query_scm_config(service_name)?;
                match ServiceStartType::from_windows_value(scm.start_type) {
                    Some(start_type) => start_type.as_cli_value().to_string(),
                    None => scm.start_type.to_string(),
                }
            }
            ServiceParameter::DisplayName => self.query_scm_config(service_name)?.display_name,
            ServiceParameter::ObjectName => {
                let account = self.query_scm_config(service_name)?.object_name;
                if account.is_empty() {
                    "LocalSystem".to_string()
                } else {
                    account
                }
            }
            ServiceParameter::DependOnService => {
                self.query_scm_config(service_name)?.dependencies.join("\n")
            }
            ServiceParameter::Description => self.query_scm_description(service_name)?,
            _ => {
                self.ensure_service_exists(service_name)?;
                let config = self.load_service_config(service_name)?;
                parameter.read(&config)
            }
        };
        println!("{value}");
        Ok(value)
    }

    fn ensure_service_exists(&self, service_name: &str) -> AppResult<()> {
        self.with_service_handle(service_name, SERVICE_QUERY_STATUS, |_| Ok(()))
    }

    fn set_scm_start_type(
        &self,
        service_name: &str,
        start_type: ServiceStartType,
    ) -> AppResult<()> {
        self.with_service_handle(service_name, SERVICE_CHANGE_CONFIG, |handle| unsafe {
            ChangeServiceConfigW(
                handle,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                SERVICE_START_TYPE(start_type.to_windows_value()),
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )?;
            Ok(())
        })
    }

    fn set_scm_display_name(&self, service_name: &str, display_name: &str) -> AppResult<()> {
        let display_name_wide = to_wide(display_name);
        self.with_service_handle(service_name, SERVICE_CHANGE_CONFIG, |handle| unsafe {
            ChangeServiceConfigW(
                handle,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                SERVICE_START_TYPE(SERVICE_NO_CHANGE),
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::from_raw(display_name_wide.as_ptr()),
            )?;
            Ok(())
        })
    }

    fn set_scm_object_name(
        &self,
        service_name: &str,
        account: &str,
        password: Option<&str>,
    ) -> AppResult<()> {
        let account_wide = to_wide(account);
        let password_wide = password.map(to_wide);
        let password_ptr = password_wide
            .as_ref()
            .map_or(PCWSTR::null(), |w| PCWSTR::from_raw(w.as_ptr()));

        self.with_service_handle(service_name, SERVICE_CHANGE_CONFIG, |handle| unsafe {
            ChangeServiceConfigW(
                handle,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                SERVICE_START_TYPE(SERVICE_NO_CHANGE),
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::from_raw(account_wide.as_ptr()),
                password_ptr,
                PCWSTR::null(),
            )?;
            Ok(())
        })
    }

    fn set_scm_dependencies(&self, service_name: &str, dependencies: &[String]) -> AppResult<()> {
        // An empty double-null string ("\0\0") clears existing dependencies,
        // whereas PCWSTR::null() means "do not change".
        let deps_wide = encode_multi_sz(dependencies);
        self.with_service_handle(service_name, SERVICE_CHANGE_CONFIG, |handle| unsafe {
            ChangeServiceConfigW(
                handle,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                SERVICE_START_TYPE(SERVICE_NO_CHANGE),
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::from_raw(deps_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )?;
            Ok(())
        })
    }

    fn set_scm_description(&self, service_name: &str, description: &str) -> AppResult<()> {
        self.with_service_handle(service_name, SERVICE_CHANGE_CONFIG, |handle| {
            set_handle_description(handle, description)
        })
    }

    fn query_scm_config(&self, service_name: &str) -> AppResult<ScmServiceConfig> {
        self.with_service_handle(service_name, SERVICE_QUERY_CONFIG, |handle| {
            query_handle_scm_config(handle)
        })
    }

    fn query_scm_description(&self, service_name: &str) -> AppResult<String> {
        self.with_service_handle(service_name, SERVICE_QUERY_CONFIG, |handle| unsafe {
            let mut needed = 0u32;
            match QueryServiceConfig2W(handle, SERVICE_CONFIG_DESCRIPTION, None, &raw mut needed) {
                Ok(()) => return Ok(String::new()),
                Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && needed > 0 => {}
                Err(err) => return Err(err.into()),
            }

            loop {
                let cap_words = needed.div_ceil(8).max(1) as usize;
                let mut buffer = vec![0u64; cap_words];
                let bytes =
                    std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), cap_words * 8);
                match QueryServiceConfig2W(
                    handle,
                    SERVICE_CONFIG_DESCRIPTION,
                    Some(&mut bytes[..needed as usize]),
                    &raw mut needed,
                ) {
                    Ok(()) => {
                        let info = &*(buffer.as_ptr().cast::<SERVICE_DESCRIPTIONW>());
                        return Ok(pwstr_to_string(info.lpDescription));
                    }
                    Err(err)
                        if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && needed > 0 =>
                    {
                        continue;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        })
    }

    fn save_service_config(&self, service_name: &str, config: &ServiceConfig) -> AppResult<()> {
        save_service_config(service_name, config)
    }

    fn load_service_config(&self, service_name: &str) -> AppResult<ServiceConfig> {
        load_service_config(service_name)
    }

    fn remove_service_config(&self, service_name: &str) {
        if let Err(error) =
            RegistryKey::delete_tree_local_machine(&parameters_key_path(service_name))
        {
            warn!("Failed to delete registry configuration: {error}");
        }
    }

    pub fn query_service_status(&self, service_name: &str) -> AppResult<()> {
        validate_service_name(service_name)?;
        self.with_service_handle(
            service_name,
            SERVICE_QUERY_STATUS,
            |service_handle| unsafe {
                let mut status = SERVICE_STATUS::default();
                QueryServiceStatus(service_handle, &raw mut status)?;

                let state_str = match status.dwCurrentState {
                    SERVICE_STOPPED => "STOPPED",
                    SERVICE_START_PENDING => "START_PENDING",
                    SERVICE_STOP_PENDING => "STOP_PENDING",
                    SERVICE_RUNNING => "RUNNING",
                    SERVICE_CONTINUE_PENDING => "CONTINUE_PENDING",
                    SERVICE_PAUSE_PENDING => "PAUSE_PENDING",
                    SERVICE_PAUSED => "PAUSED",
                    other => return Err(AppError::InvalidServiceState(other.0)),
                };

                println!("Service Name: {service_name}");
                println!("State: {state_str}");
                println!("Exit Code: {}", status.dwWin32ExitCode);
                println!(
                    "Service Specific Exit Code: {}",
                    status.dwServiceSpecificExitCode
                );
                println!("Checkpoint: {}", status.dwCheckPoint);
                println!("Wait Hint: {}ms", status.dwWaitHint);
                Ok(())
            },
        )
    }

    pub fn list_nssm_services(&self) -> AppResult<()> {
        let win32_services = self.enum_win32_service_names()?;

        println!("Services managed by nssm-rs:");
        let mut found_any = false;

        for service_name in win32_services {
            if self.is_managed_by_nssm_rs(&service_name) {
                println!("  {service_name}");
                found_any = true;
            }
        }

        if !found_any {
            println!("  (none)");
        }

        Ok(())
    }

    fn enum_win32_service_names(&self) -> AppResult<Vec<String>> {
        unsafe {
            let mut bytes_needed = 0u32;
            let mut services_returned = 0u32;
            let mut resume_handle = 0u32;

            let probe = EnumServicesStatusExW(
                self.handle,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                None,
                &raw mut bytes_needed,
                &raw mut services_returned,
                Some(&raw mut resume_handle),
                PCWSTR::null(),
            );

            match probe {
                Ok(()) => return Ok(Vec::new()),
                Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() && bytes_needed > 0 => {}
                Err(err) => return Err(err.into()),
            }

            loop {
                resume_handle = 0;
                let cap_words = bytes_needed.div_ceil(8).max(1) as usize;
                let mut buffer = vec![0u64; cap_words];
                let slice =
                    std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), cap_words * 8);

                match EnumServicesStatusExW(
                    self.handle,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    Some(slice),
                    &raw mut bytes_needed,
                    &raw mut services_returned,
                    Some(&raw mut resume_handle),
                    PCWSTR::null(),
                ) {
                    Ok(()) => {
                        let entries = std::slice::from_raw_parts(
                            buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                            services_returned as usize,
                        );
                        let mut names: Vec<String> = entries
                            .iter()
                            .map(|entry| pwstr_to_string(entry.lpServiceName))
                            .filter(|name| !name.is_empty())
                            .collect();
                        names.sort_unstable_by_key(|n| n.to_ascii_lowercase());
                        return Ok(names);
                    }
                    Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() && bytes_needed > 0 => {
                        continue;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }

    fn is_managed_by_nssm_rs(&self, service_name: &str) -> bool {
        if !has_nssm_config(service_name) {
            return false;
        }
        match self.query_scm_config(service_name) {
            Ok(scm) => is_nssm_rs_binary_path(&scm.binary_path),
            Err(_) => false,
        }
    }

    fn with_service_handle<F, T>(
        &self,
        service_name: &str,
        access: u32,
        callback: F,
    ) -> AppResult<T>
    where
        F: FnOnce(SC_HANDLE) -> AppResult<T>,
    {
        let service_name_wide = to_wide(service_name);
        let service_handle = unsafe {
            OpenServiceW(
                self.handle,
                PCWSTR::from_raw(service_name_wide.as_ptr()),
                access,
            )
        }?;

        let result = callback(service_handle);
        unsafe {
            let _ = CloseServiceHandle(service_handle);
        }
        result
    }
}

impl Drop for ServiceManager {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.handle);
        }
    }
}

fn set_handle_description(handle: SC_HANDLE, description: &str) -> AppResult<()> {
    let mut description_wide = to_wide(description);
    unsafe {
        let info = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR::from_raw(description_wide.as_mut_ptr()),
        };
        ChangeServiceConfig2W(
            handle,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&raw const info).cast()),
        )?;
        Ok(())
    }
}

fn query_handle_scm_config(handle: SC_HANDLE) -> AppResult<ScmServiceConfig> {
    unsafe {
        let mut needed = 0u32;
        match QueryServiceConfigW(handle, None, 0, &raw mut needed) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && needed > 0 => {}
            Err(err) => return Err(err.into()),
        }

        loop {
            let cap_words = needed.div_ceil(8).max(1) as usize;
            let mut buffer = vec![0u64; cap_words];
            match QueryServiceConfigW(
                handle,
                Some(buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>()),
                (cap_words * 8) as u32,
                &raw mut needed,
            ) {
                Ok(()) => {
                    let config = &*(buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>());
                    return Ok(ScmServiceConfig {
                        start_type: config.dwStartType.0,
                        binary_path: pwstr_to_string(config.lpBinaryPathName),
                        display_name: pwstr_to_string(config.lpDisplayName),
                        object_name: pwstr_to_string(config.lpServiceStartName),
                        dependencies: pwstr_multi_sz_to_vec(config.lpDependencies),
                    });
                }
                Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && needed > 0 => {
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
}

fn has_nssm_config(service_name: &str) -> bool {
    RegistryKey::open_local_machine(&parameters_key_path(service_name), KEY_READ)
        .and_then(|key| key.get_string("Application"))
        .map(|value| value.is_some())
        .unwrap_or(false)
}

/// Checks whether a service's `lpBinaryPathName` invokes `nssm-rs` (rather than
/// original C++ `nssm.exe` or an unrelated service binary).
fn is_nssm_rs_binary_path(binary_path: &str) -> bool {
    let Some(exe) = extract_executable_path(binary_path) else {
        return false;
    };
    let Some(stem) = Path::new(&exe).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if stem.eq_ignore_ascii_case("nssm-rs") {
        return true;
    }
    if let Ok(current) = std::env::current_exe()
        && let Some(current_stem) = current.file_stem().and_then(|s| s.to_str())
    {
        return stem.eq_ignore_ascii_case(current_stem);
    }
    false
}

pub fn save_service_config(service_name: &str, config: &ServiceConfig) -> AppResult<()> {
    validate_service_name(service_name)?;
    let key = RegistryKey::create_local_machine(&parameters_key_path(service_name), KEY_WRITE)?;

    key.set_string("Application", &config.application.to_string_lossy())?;
    set_or_delete_path(&key, "AppDirectory", config.app_directory.as_ref())?;
    set_or_delete_string(&key, "AppParameters", config.app_parameters.as_deref())?;
    key.set_dword("AppPriority", config.app_priority.to_windows_value())?;
    set_or_delete_string(&key, "AppAffinity", config.app_affinity.as_deref())?;
    key.set_dword("AppNoConsole", u32::from(config.app_no_console))?;
    key.set_dword("AppThrottle", config.app_throttle)?;
    key.set_dword("AppStopMethodSkip", config.app_stop_method_skip)?;
    key.set_dword("AppStopMethodConsole", config.app_stop_method_console)?;
    key.set_dword("AppStopMethodWindow", config.app_stop_method_window)?;
    key.set_dword("AppStopMethodThreads", config.app_stop_method_threads)?;
    key.set_dword("AppRestartDelay", config.app_restart_delay)?;
    key.set_string(
        "AppExitDefault",
        config.app_exit_default.as_registry_value(),
    )?;
    set_or_delete_path(&key, "AppStdout", config.app_stdout.as_ref())?;
    set_or_delete_path(&key, "AppStderr", config.app_stderr.as_ref())?;
    set_or_delete_path(&key, "AppStdin", config.app_stdin.as_ref())?;

    key.set_dword("AppRotateFiles", u32::from(config.app_rotate_files))?;
    key.set_dword("AppRotateOnline", u32::from(config.app_rotate_online))?;
    key.set_dword("AppRotateSeconds", config.app_rotate_seconds)?;
    key.set_dword(
        "AppRotateBytes",
        (config.app_rotate_bytes & 0xFFFF_FFFF) as u32,
    )?;
    let rotate_high = (config.app_rotate_bytes >> 32) as u32;
    if rotate_high > 0 {
        key.set_dword("AppRotateBytesHigh", rotate_high)?;
    } else {
        key.delete_value("AppRotateBytesHigh")?;
    }

    if config.app_environment.is_empty() {
        key.delete_value("AppEnvironment")?;
    } else {
        key.set_multi_string("AppEnvironment", &config.app_environment)?;
    }
    if config.app_environment_extra.is_empty() {
        key.delete_value("AppEnvironmentExtra")?;
    } else {
        key.set_multi_string("AppEnvironmentExtra", &config.app_environment_extra)?;
    }

    Ok(())
}

pub fn load_service_config(service_name: &str) -> AppResult<ServiceConfig> {
    validate_service_name(service_name)?;
    let key = RegistryKey::open_local_machine(&parameters_key_path(service_name), KEY_READ)?;
    let mut config = ServiceConfig::default();

    if let Some(value) = key.get_string("Application")? {
        config.application = PathBuf::from(value);
    }
    if let Some(value) = key.get_string("AppDirectory")? {
        config.app_directory = (!value.is_empty()).then(|| PathBuf::from(value));
    }
    if let Some(value) = key.get_string("AppParameters")? {
        config.app_parameters = (!value.is_empty()).then_some(value);
    }
    if let Some(value) = key.get_dword("AppPriority")? {
        config.app_priority = ProcessPriority::from_windows_value(value);
    }
    if let Some(value) = key.get_string("AppAffinity")? {
        config.app_affinity = (!value.trim().is_empty()).then_some(value);
    }
    if let Some(value) = key.get_dword("AppNoConsole")? {
        config.app_no_console = value != 0;
    }
    if let Some(value) = key.get_dword("AppThrottle")? {
        config.app_throttle = value;
    }
    if let Some(value) = key.get_dword("AppStopMethodSkip")? {
        config.app_stop_method_skip = value;
    }
    if let Some(value) = key.get_dword("AppStopMethodConsole")? {
        config.app_stop_method_console = value;
    }
    if let Some(value) = key.get_dword("AppStopMethodWindow")? {
        config.app_stop_method_window = value;
    }
    if let Some(value) = key.get_dword("AppStopMethodThreads")? {
        config.app_stop_method_threads = value;
    }
    if let Some(value) = key.get_dword("AppRestartDelay")? {
        config.app_restart_delay = value;
    }
    if let Some(value) = key.get_string("AppExitDefault")?
        && let Some(exit_action) = ExitAction::parse_str(&value)
    {
        config.app_exit_default = exit_action;
    }
    if let Some(value) = key.get_string("AppStdout")? {
        config.app_stdout = (!value.is_empty()).then(|| PathBuf::from(value));
    }
    if let Some(value) = key.get_string("AppStderr")? {
        config.app_stderr = (!value.is_empty()).then(|| PathBuf::from(value));
    }
    if let Some(value) = key.get_string("AppStdin")? {
        config.app_stdin = (!value.is_empty()).then(|| PathBuf::from(value));
    }
    if let Some(value) = key.get_dword("AppRotateFiles")? {
        config.app_rotate_files = value != 0;
    }
    if let Some(value) = key.get_dword("AppRotateOnline")? {
        config.app_rotate_online = value != 0;
    }
    if let Some(value) = key.get_dword("AppRotateSeconds")? {
        config.app_rotate_seconds = value;
    }
    let rotate_low = key.get_dword("AppRotateBytes")?;
    let rotate_high = key.get_dword("AppRotateBytesHigh")?;
    if rotate_low.is_some() || rotate_high.is_some() {
        let low = u64::from(rotate_low.unwrap_or(0));
        let high = u64::from(rotate_high.unwrap_or(0));
        config.app_rotate_bytes = (high << 32) | low;
    }
    if let Some(values) = key.get_multi_string("AppEnvironment")? {
        config.app_environment = values;
    }
    if let Some(values) = key.get_multi_string("AppEnvironmentExtra")? {
        config.app_environment_extra = values;
    }

    Ok(config)
}

fn pwstr_to_string(value: PWSTR) -> String {
    if value.is_null() {
        String::new()
    } else {
        unsafe { value.to_string().unwrap_or_default() }
    }
}

/// Decodes a double-null-terminated `PWSTR` (`lpDependencies` in `QUERY_SERVICE_CONFIGW`).
fn pwstr_multi_sz_to_vec(value: PWSTR) -> Vec<String> {
    if value.is_null() {
        return Vec::new();
    }
    unsafe {
        let ptr = value.0;
        let mut len = 0usize;
        // Scan until double-null terminator (or empty single null at start).
        if *ptr == 0 {
            return Vec::new();
        }
        while !(*ptr.add(len) == 0 && *ptr.add(len + 1) == 0) {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len + 1);
        decode_multi_sz(slice)
    }
}

fn parameters_key_path(service_name: &str) -> String {
    format!("{SERVICES_ROOT}\\{service_name}\\{PARAMETERS_SUBKEY}")
}

fn single_value(parameter: ServiceParameter, values: &[String]) -> AppResult<&str> {
    match values {
        [value] => Ok(value),
        _ => Err(AppError::Message(format!(
            "Parameter '{}' expects exactly one value, got {}",
            parameter.as_str(),
            values.len()
        ))),
    }
}

fn set_or_delete_path(key: &RegistryKey, name: &str, value: Option<&PathBuf>) -> AppResult<()> {
    match value {
        Some(path) => key.set_string(name, &path.to_string_lossy()),
        None => key.delete_value(name),
    }
}

fn set_or_delete_string(key: &RegistryKey, name: &str, value: Option<&str>) -> AppResult<()> {
    match value {
        Some(value) => key.set_string(name, value),
        None => key.delete_value(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_path_detection_distinguishes_nssm_rs_from_original_nssm() {
        assert!(is_nssm_rs_binary_path(
            r#""C:\Program Files\nssm-rs\nssm-rs.exe" run MyService"#
        ));
        assert!(is_nssm_rs_binary_path(r"C:\Tools\NSSM-RS.EXE run Web"));
        assert!(!is_nssm_rs_binary_path(r#""C:\Tools\nssm\nssm.exe""#));
        assert!(!is_nssm_rs_binary_path(
            r"C:\Windows\System32\svchost.exe -k netsvcs"
        ));
    }

    #[test]
    fn pwstr_multi_sz_decodes_double_null_dependencies() {
        let mut encoded = encode_multi_sz(&["Tcpip".to_string(), "EventLog".to_string()]);
        let decoded = pwstr_multi_sz_to_vec(PWSTR::from_raw(encoded.as_mut_ptr()));
        assert_eq!(decoded, vec!["Tcpip", "EventLog"]);

        let mut empty = vec![0u16, 0u16];
        assert!(pwstr_multi_sz_to_vec(PWSTR::from_raw(empty.as_mut_ptr())).is_empty());
        assert!(pwstr_multi_sz_to_vec(PWSTR::null()).is_empty());
    }
}
