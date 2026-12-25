use std::ffi::OsString;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Console::{AllocConsole, CTRL_C_EVENT};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, GetProcessAffinityMask, INFINITE, OpenProcess,
    PROCESS_CREATION_FLAGS, PROCESS_QUERY_INFORMATION, PROCESS_SET_INFORMATION, SetEvent,
    SetPriorityClass, SetProcessAffinityMask, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
};

use crate::config::{ExitAction, ServiceConfig, parse_affinity_spec};
use crate::error::{AppError, AppResult};
use crate::security::{
    OnlineRotatingWriter, open_append_no_reparse, open_read_no_reparse, rotate_file_before_launch,
};

const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

/// Grace period after `TerminateJobObject` / `TerminateProcess` before giving up waiting.
const KILL_WAIT_MS: u32 = 5000;

define_windows_service!(ffi_service_main, service_main);

/// Thread-safe Win32 manual-reset event used to wake kernel waits without polling.
pub struct ShutdownSignal {
    handle: OwnedHandle,
}

impl ShutdownSignal {
    pub fn new() -> AppResult<Arc<Self>> {
        let raw = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        Ok(Arc::new(Self { handle }))
    }

    fn win32_handle(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    pub fn trigger(&self) {
        unsafe {
            let _ = SetEvent(self.win32_handle());
        }
    }

    #[must_use]
    pub fn is_triggered(&self) -> bool {
        unsafe { WaitForSingleObject(self.win32_handle(), 0) == WAIT_OBJECT_0 }
    }

    /// Waits up to `timeout` for the shutdown signal. Returns `true` if signaled.
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let mut remaining_ms = timeout.as_millis();
        while remaining_ms > 0 {
            let chunk_ms = u32::try_from(remaining_ms)
                .unwrap_or(INFINITE - 1)
                .min(INFINITE - 1);
            let res = unsafe { WaitForSingleObject(self.win32_handle(), chunk_ms) };
            if res == WAIT_OBJECT_0 {
                return true;
            }
            remaining_ms = remaining_ms.saturating_sub(u128::from(chunk_ms));
        }
        self.is_triggered()
    }

    pub fn wait_infinite(&self) {
        unsafe {
            let _ = WaitForSingleObject(self.win32_handle(), INFINITE);
        }
    }
}

enum ChildWaitOutcome {
    ShutdownRequested,
    Exited(i32),
    WaitFailed(io::Error),
}

enum LoopControl {
    Restart(Option<Instant>),
    Exit(ServiceExitCode),
    /// The application exited, and `AppExitAction=Ignore` keeps the service
    /// running until an explicit stop is requested.
    Idle,
}

pub struct RunningChild {
    pub child: Child,
    job: ChildJob,
    stdout_thread: Option<thread::JoinHandle<()>>,
    stderr_thread: Option<thread::JoinHandle<()>>,
}

struct ChildJob {
    handle: OwnedHandle,
}

impl ChildJob {
    fn win32_handle(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    fn terminate(&self, exit_code: u32) -> io::Result<()> {
        unsafe { TerminateJobObject(self.win32_handle(), exit_code).map_err(io::Error::other) }
    }
}

pub fn run_service(service_name: String) -> AppResult<()> {
    service_dispatcher::start(service_name, ffi_service_main)?;
    Ok(())
}

fn service_main(arguments: Vec<OsString>) {
    info!("Service main function started");

    let service_name = arguments
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or("nssm-rs")
        .to_string();
    debug!("Service dispatched for '{service_name}'");

    if let Err(error) = run_service_main(&service_name) {
        error!("Service '{service_name}' failed: {error}");
    }
}

fn run_service_main(service_name: &str) -> AppResult<()> {
    let shutdown_signal = ShutdownSignal::new()?;
    let status_handle = register_service_handler(service_name, Arc::clone(&shutdown_signal))?;

    if let Err(error) = set_start_pending_status(&status_handle) {
        warn!("Failed to report START_PENDING to the SCM: {error}");
    }

    // Always notify the SCM that the service stopped, even when startup fails.
    let exit_code = match service_loop(&status_handle, &shutdown_signal, service_name) {
        Ok(exit_code) => exit_code,
        Err(error) => {
            error!("Service '{service_name}' failed: {error}");
            ServiceExitCode::ServiceSpecific(1)
        }
    };

    set_stopped_status(&status_handle, exit_code)?;
    Ok(())
}

fn service_loop(
    status_handle: &ServiceStatusHandle,
    shutdown_signal: &ShutdownSignal,
    service_name: &str,
) -> AppResult<ServiceExitCode> {
    let config = crate::service_manager::load_service_config(service_name)?;

    if !config.app_no_console {
        unsafe {
            if AllocConsole().is_err() {
                debug!("AllocConsole returned an error (a console may already be attached)");
            }
        }
        install_ctrlc_guard()?;
    }

    let mut restart_after: Option<Instant> = None;
    let mut consecutive_failures = 0u32;
    let mut reported_running = false;

    loop {
        if wait_for_restart_delay(shutdown_signal, restart_after) {
            return Ok(ServiceExitCode::NO_ERROR);
        }

        let mut running_child = match launch_child(&config) {
            Ok(child) => child,
            Err(error) => {
                error!("Failed to launch application: {error}");
                return Ok(ServiceExitCode::ServiceSpecific(1));
            }
        };

        // Only report RUNNING once the application has actually been launched;
        // a broken configuration fails startup instead of flapping RUNNING -> STOPPED.
        if !reported_running {
            set_running_status(status_handle)?;
            reported_running = true;
        }

        let control = monitor_child(
            Some(status_handle),
            shutdown_signal,
            &config,
            &mut running_child,
            &mut consecutive_failures,
        );
        finalize_child(running_child);

        match control {
            LoopControl::Restart(next_restart) => {
                restart_after = next_restart;
            }
            LoopControl::Exit(exit_code) => return Ok(exit_code),
            LoopControl::Idle => {
                info!("AppExitAction=Ignore: service stays running until stopped");
                shutdown_signal.wait_infinite();
                report_stop_progress(Some(status_handle), &mut 0, Duration::from_secs(2));
                return Ok(ServiceExitCode::NO_ERROR);
            }
        }
    }
}

fn register_service_handler(
    service_name: &str,
    shutdown_signal: Arc<ShutdownSignal>,
) -> AppResult<ServiceStatusHandle> {
    let service_name_for_handler = service_name.to_string();
    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            ServiceControl::Stop | ServiceControl::Shutdown => {
                info!("Service '{service_name_for_handler}' received stop signal");
                shutdown_signal.trigger();
                ServiceControlHandlerResult::NoError
            }
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    Ok(service_control_handler::register(
        service_name,
        event_handler,
    )?)
}

fn set_start_pending_status(status_handle: &ServiceStatusHandle) -> AppResult<()> {
    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::StartPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    })?;
    Ok(())
}

fn set_running_status(status_handle: &ServiceStatusHandle) -> AppResult<()> {
    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;
    Ok(())
}

fn set_stop_pending_status(
    status_handle: &ServiceStatusHandle,
    checkpoint: u32,
    wait_hint: Duration,
) -> AppResult<()> {
    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::StopPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint,
        wait_hint,
        process_id: None,
    })?;
    Ok(())
}

fn set_stopped_status(
    status_handle: &ServiceStatusHandle,
    exit_code: ServiceExitCode,
) -> AppResult<()> {
    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;
    Ok(())
}

fn install_ctrlc_guard() -> AppResult<()> {
    static CTRLC_INIT: Once = Once::new();
    let mut init_error: Option<ctrlc::Error> = None;
    CTRLC_INIT.call_once(|| {
        if let Err(err) = ctrlc::set_handler(|| {}) {
            init_error = Some(err);
        }
    });
    if let Some(err) = init_error {
        return Err(AppError::from(err));
    }
    Ok(())
}

/// Waits until `restart_after` or until shutdown is triggered.
/// Returns `true` if shutdown was signaled while waiting.
fn wait_for_restart_delay(
    shutdown_signal: &ShutdownSignal,
    restart_after: Option<Instant>,
) -> bool {
    let Some(delay_until) = restart_after else {
        return shutdown_signal.is_triggered();
    };
    let now = Instant::now();
    if now >= delay_until {
        return shutdown_signal.is_triggered();
    }
    shutdown_signal.wait_timeout(delay_until - now)
}

enum OnlineWriters {
    None,
    Active {
        stdout: Option<Arc<Mutex<OnlineRotatingWriter>>>,
        stderr: Option<Arc<Mutex<OnlineRotatingWriter>>>,
    },
}

/// Launches the configured child process inside a kill-on-close Job Object and
/// wires I/O redirection, priority, and CPU affinity.
pub fn launch_child(config: &ServiceConfig) -> AppResult<RunningChild> {
    let (mut command, online_writers) = build_command(config)?;
    let mut child = command.spawn()?;
    let child_id = child.id();
    info!("Application launched with PID: {child_id}");

    let job = match create_child_job().and_then(|job| {
        assign_child_to_job(&job, &child)?;
        Ok(job)
    }) {
        Ok(job) => job,
        Err(error) => {
            error!("Failed to attach child process {child_id} to cleanup job: {error}");
            kill_child_after_launch_failure(&mut child);
            return Err(error);
        }
    };

    apply_child_process_settings(child_id, config);

    let (stdout_thread, stderr_thread) = match online_writers {
        OnlineWriters::None => (None, None),
        OnlineWriters::Active { stdout, stderr } => (
            spawn_online_output_thread(child.stdout.take(), stdout, "stdout"),
            spawn_online_output_thread(child.stderr.take(), stderr, "stderr"),
        ),
    };

    Ok(RunningChild {
        child,
        job,
        stdout_thread,
        stderr_thread,
    })
}

fn create_child_job() -> AppResult<ChildJob> {
    unsafe {
        let raw = CreateJobObjectW(None, PCWSTR::null())?;
        let job = ChildJob {
            handle: OwnedHandle::from_raw_handle(raw.0),
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        SetInformationJobObject(
            job.win32_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;

        Ok(job)
    }
}

fn assign_child_to_job(job: &ChildJob, child: &Child) -> AppResult<()> {
    unsafe {
        AssignProcessToJobObject(job.win32_handle(), HANDLE(child.as_raw_handle()))?;
    }
    Ok(())
}

fn kill_child_after_launch_failure(child: &mut Child) {
    if let Err(error) = child.kill() {
        warn!(
            "Failed to kill child process {} after launch setup failed: {error}",
            child.id()
        );
    }
    let _ = child.wait();
}

fn build_command(config: &ServiceConfig) -> AppResult<(Command, OnlineWriters)> {
    let mut command = Command::new(&config.application);
    command.current_dir(resolve_working_dir(config));

    if let Some(parameters) = &config.app_parameters {
        command.args(crate::cmdline::parse_command_line(parameters));
    }

    if config.app_no_console {
        command.creation_flags(CREATE_NO_WINDOW.0);
    }

    if !config.app_environment.is_empty() {
        command.env_clear();
        for env_var in &config.app_environment {
            if let Some((key, value)) = env_var.split_once('=') {
                command.env(key, value);
            }
        }
    }

    for env_var in &config.app_environment_extra {
        if let Some((key, value)) = env_var.split_once('=') {
            command.env(key, value);
        }
    }

    let online_writers = configure_stdio(&mut command, config)?;
    Ok((command, online_writers))
}

fn resolve_working_dir(config: &ServiceConfig) -> PathBuf {
    config.app_directory.as_ref().cloned().unwrap_or_else(|| {
        config
            .application
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    })
}

fn same_redirection_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn configure_stdio(command: &mut Command, config: &ServiceConfig) -> AppResult<OnlineWriters> {
    if let Some(path) = &config.app_stdin {
        let file = open_read_no_reparse(path).map_err(|error| {
            AppError::Message(format!(
                "Failed to open AppStdin file '{}': {error}",
                path.display()
            ))
        })?;
        command.stdin(Stdio::from(file));
    } else if config.app_no_console {
        command.stdin(Stdio::null());
    }

    let use_online_rotation = config.app_rotate_files && config.app_rotate_online;

    if use_online_rotation && (config.app_stdout.is_some() || config.app_stderr.is_some()) {
        let mut stdout_writer = None;
        let mut stderr_writer = None;

        match (&config.app_stdout, &config.app_stderr) {
            (Some(out_path), Some(err_path)) if same_redirection_path(out_path, err_path) => {
                command.stdout(Stdio::piped());
                command.stderr(Stdio::piped());
                match OnlineRotatingWriter::open(
                    out_path.clone(),
                    config.app_rotate_bytes,
                    config.app_rotate_seconds,
                ) {
                    Ok(writer) => {
                        let shared = Arc::new(Mutex::new(writer));
                        stdout_writer = Some(Arc::clone(&shared));
                        stderr_writer = Some(shared);
                    }
                    Err(error) => {
                        error!(
                            "Failed to open shared redirection file '{}': {error}; output will be discarded",
                            out_path.display()
                        );
                    }
                }
            }
            (out_opt, err_opt) => {
                if let Some(out_path) = out_opt {
                    command.stdout(Stdio::piped());
                    match OnlineRotatingWriter::open(
                        out_path.clone(),
                        config.app_rotate_bytes,
                        config.app_rotate_seconds,
                    ) {
                        Ok(writer) => stdout_writer = Some(Arc::new(Mutex::new(writer))),
                        Err(error) => error!(
                            "Failed to open stdout redirection file '{}': {error}; output will be discarded",
                            out_path.display()
                        ),
                    }
                } else if config.app_no_console {
                    command.stdout(Stdio::null());
                }

                if let Some(err_path) = err_opt {
                    command.stderr(Stdio::piped());
                    match OnlineRotatingWriter::open(
                        err_path.clone(),
                        config.app_rotate_bytes,
                        config.app_rotate_seconds,
                    ) {
                        Ok(writer) => stderr_writer = Some(Arc::new(Mutex::new(writer))),
                        Err(error) => error!(
                            "Failed to open stderr redirection file '{}': {error}; output will be discarded",
                            err_path.display()
                        ),
                    }
                } else if config.app_no_console {
                    command.stderr(Stdio::null());
                }
            }
        }

        return Ok(OnlineWriters::Active {
            stdout: stdout_writer,
            stderr: stderr_writer,
        });
    }

    // Direct kernel file inheritance: zero extra pump threads and zero user-space copies.
    if config.app_rotate_files {
        if let Some(out_path) = &config.app_stdout
            && let Err(err) = rotate_file_before_launch(
                out_path,
                config.app_rotate_bytes,
                config.app_rotate_seconds,
            )
        {
            warn!(
                "Pre-launch rotation skipped for '{}': {err}",
                out_path.display()
            );
        }
        if let Some(err_path) = &config.app_stderr {
            let shared_with_stdout = config
                .app_stdout
                .as_deref()
                .is_some_and(|out| same_redirection_path(out, err_path));
            if !shared_with_stdout
                && let Err(err) = rotate_file_before_launch(
                    err_path,
                    config.app_rotate_bytes,
                    config.app_rotate_seconds,
                )
            {
                warn!(
                    "Pre-launch rotation skipped for '{}': {err}",
                    err_path.display()
                );
            }
        }
    }

    match (&config.app_stdout, &config.app_stderr) {
        (Some(out_path), Some(err_path)) if same_redirection_path(out_path, err_path) => {
            match open_append_no_reparse(out_path) {
                Ok(file) => match file.try_clone() {
                    Ok(cloned) => {
                        command.stdout(Stdio::from(file));
                        command.stderr(Stdio::from(cloned));
                    }
                    Err(error) => {
                        error!(
                            "Failed to duplicate redirection handle for '{}': {error}",
                            out_path.display()
                        );
                        command.stdout(Stdio::from(file));
                        command.stderr(Stdio::null());
                    }
                },
                Err(error) => {
                    error!(
                        "Failed to open shared redirection file '{}': {error}; output will be discarded",
                        out_path.display()
                    );
                    command.stdout(Stdio::null());
                    command.stderr(Stdio::null());
                }
            }
        }
        (out_opt, err_opt) => {
            if let Some(out_path) = out_opt {
                match open_append_no_reparse(out_path) {
                    Ok(file) => {
                        command.stdout(Stdio::from(file));
                    }
                    Err(error) => {
                        error!(
                            "Failed to open stdout redirection file '{}': {error}; output will be discarded",
                            out_path.display()
                        );
                        command.stdout(Stdio::null());
                    }
                }
            } else if config.app_no_console {
                command.stdout(Stdio::null());
            }

            if let Some(err_path) = err_opt {
                match open_append_no_reparse(err_path) {
                    Ok(file) => {
                        command.stderr(Stdio::from(file));
                    }
                    Err(error) => {
                        error!(
                            "Failed to open stderr redirection file '{}': {error}; output will be discarded",
                            err_path.display()
                        );
                        command.stderr(Stdio::null());
                    }
                }
            } else if config.app_no_console {
                command.stderr(Stdio::null());
            }
        }
    }

    Ok(OnlineWriters::None)
}

fn apply_child_process_settings(child_id: u32, config: &ServiceConfig) {
    let desired_affinity = config
        .app_affinity
        .as_deref()
        .and_then(|spec| parse_affinity_spec(spec).ok().flatten());

    unsafe {
        let access = PROCESS_SET_INFORMATION | PROCESS_QUERY_INFORMATION;
        match OpenProcess(access, false, child_id) {
            Ok(process_handle) => {
                if let Err(error) = SetPriorityClass(
                    process_handle,
                    PROCESS_CREATION_FLAGS(config.app_priority.to_windows_value()),
                ) {
                    warn!("Failed to set process priority for child {child_id}: {error}");
                }

                if let Some(mask) = desired_affinity {
                    let mut proc_mask = 0usize;
                    let mut sys_mask = 0usize;
                    let effective_mask = if GetProcessAffinityMask(
                        process_handle,
                        &raw mut proc_mask,
                        &raw mut sys_mask,
                    )
                    .is_ok()
                        && (mask & sys_mask) != 0
                    {
                        mask & sys_mask
                    } else {
                        mask
                    };

                    if let Err(error) = SetProcessAffinityMask(process_handle, effective_mask) {
                        warn!(
                            "Failed to set CPU affinity mask 0x{effective_mask:x} for child {child_id}: {error}"
                        );
                    }
                }

                let _ = CloseHandle(process_handle);
            }
            Err(error) => {
                warn!("Failed to open child process {child_id} to apply settings: {error}");
            }
        }
    }
}

fn spawn_online_output_thread<T>(
    stream: Option<T>,
    writer: Option<Arc<Mutex<OnlineRotatingWriter>>>,
    stream_name: &'static str,
) -> Option<thread::JoinHandle<()>>
where
    T: Read + Send + 'static,
{
    stream.map(|stream| thread::spawn(move || pump_online_output(stream, writer, stream_name)))
}

/// Drains a child output pipe for online log rotation.
///
/// Always continues draining the pipe even if file writes fail so the child
/// process never blocks on a full anonymous pipe buffer.
fn pump_online_output<T: Read>(
    mut stream: T,
    mut writer: Option<Arc<Mutex<OnlineRotatingWriter>>>,
    stream_name: &'static str,
) {
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let chunk = &buffer[..count];
                if let Some(shared_writer) = writer.as_ref() {
                    let write_res = match shared_writer.lock() {
                        Ok(mut guard) => guard.write_chunk(chunk),
                        Err(poisoned) => poisoned.into_inner().write_chunk(chunk),
                    };
                    if let Err(error) = write_res {
                        error!(
                            "Failed to write {stream_name} redirection output: {error}; remaining output will be discarded"
                        );
                        writer = None;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

/// Waits in the kernel on both the child process handle and the shutdown event
/// simultaneously (0% idle CPU, sub-millisecond reaction time).
fn wait_child_or_shutdown(child: &mut Child, shutdown_signal: &ShutdownSignal) -> ChildWaitOutcome {
    let handles = [
        HANDLE(child.as_raw_handle()),
        shutdown_signal.win32_handle(),
    ];
    let wait_res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };

    if wait_res == WAIT_OBJECT_0 {
        match child.wait() {
            Ok(status) => ChildWaitOutcome::Exited(status.code().unwrap_or(1)),
            Err(err) => ChildWaitOutcome::WaitFailed(err),
        }
    } else if wait_res.0 == WAIT_OBJECT_0.0 + 1 {
        ChildWaitOutcome::ShutdownRequested
    } else {
        ChildWaitOutcome::WaitFailed(io::Error::last_os_error())
    }
}

fn monitor_child(
    status_handle: Option<&ServiceStatusHandle>,
    shutdown_signal: &ShutdownSignal,
    config: &ServiceConfig,
    running_child: &mut RunningChild,
    consecutive_failures: &mut u32,
) -> LoopControl {
    let start_time = Instant::now();

    match wait_child_or_shutdown(&mut running_child.child, shutdown_signal) {
        ChildWaitOutcome::ShutdownRequested => {
            info!("Shutting down service");
            report_stop_progress(status_handle, &mut 0, stop_wait_hint(config));
            stop_child_process(status_handle, running_child, config);
            LoopControl::Exit(ServiceExitCode::NO_ERROR)
        }
        ChildWaitOutcome::Exited(exit_code) => {
            let runtime = start_time.elapsed();
            info!("Application exited with code {exit_code} after {runtime:?}");
            let service_exit_code = exit_code_to_service_code(exit_code);

            match config.app_exit_default {
                ExitAction::Restart => LoopControl::Restart(calculate_restart_delay(
                    config,
                    runtime,
                    consecutive_failures,
                )),
                ExitAction::Ignore => LoopControl::Idle,
                ExitAction::Exit => LoopControl::Exit(service_exit_code),
            }
        }
        ChildWaitOutcome::WaitFailed(error) => {
            error!("Failed waiting on child process handle: {error}");
            report_stop_progress(status_handle, &mut 0, stop_wait_hint(config));
            stop_child_process(status_handle, running_child, config);
            LoopControl::Exit(ServiceExitCode::ServiceSpecific(1))
        }
    }
}

/// Stops a `RunningChild` using the configured escalation sequence and joins
/// all I/O threads safely without deadlocking on grandchild pipes.
pub fn stop_and_finalize_child(running_child: RunningChild, config: &ServiceConfig) {
    let mut running_child = running_child;
    stop_child_process(None, &mut running_child, config);
    finalize_child(running_child);
}

/// Tears down the child Job Object BEFORE joining output pump threads.
///
/// Dropping `job` first closes the `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` handle,
/// guaranteeing the kernel terminates any surviving child/grandchild processes
/// and closes their inherited stdout/stderr pipe write handles so `.join()`
/// cannot deadlock.
pub fn finalize_child(running_child: RunningChild) {
    let RunningChild {
        mut child,
        job,
        stdout_thread,
        stderr_thread,
    } = running_child;

    drop(job);
    let _ = child.wait();
    drop(child);

    if let Some(thread) = stdout_thread {
        let _ = thread.join();
    }
    if let Some(thread) = stderr_thread {
        let _ = thread.join();
    }
}

fn calculate_restart_delay(
    config: &ServiceConfig,
    runtime: Duration,
    consecutive_failures: &mut u32,
) -> Option<Instant> {
    let delay = restart_delay_duration(config, runtime, consecutive_failures);
    (delay.as_millis() > 0).then(|| Instant::now() + delay)
}

/// Exponential backoff for rapidly failing applications: runtimes below
/// `AppThrottle` count as failures and back off $2^n$ seconds (capped at
/// 256s); a healthy runtime resets the counter and uses `AppRestartDelay`.
pub fn restart_delay_duration(
    config: &ServiceConfig,
    runtime: Duration,
    consecutive_failures: &mut u32,
) -> Duration {
    if runtime.as_millis() < u128::from(config.app_throttle) {
        *consecutive_failures += 1;
        let millis = (2u64.pow((*consecutive_failures).min(8))) * 1000;
        Duration::from_millis(millis.min(256_000))
    } else {
        *consecutive_failures = 0;
        Duration::from_millis(u64::from(config.app_restart_delay))
    }
}

fn exit_code_to_service_code(exit_code: i32) -> ServiceExitCode {
    if exit_code == 0 {
        ServiceExitCode::NO_ERROR
    } else {
        ServiceExitCode::ServiceSpecific(exit_code as u32)
    }
}

/// Total stop budget reported to the SCM, covering every enabled stop
/// method plus the kill grace period.
fn stop_wait_hint(config: &ServiceConfig) -> Duration {
    let mut total_ms = u64::from(KILL_WAIT_MS) + 2000;
    if !config.app_no_console && (config.app_stop_method_skip & 1) == 0 {
        total_ms += u64::from(config.app_stop_method_console);
    }
    if (config.app_stop_method_skip & 2) == 0 {
        total_ms += u64::from(config.app_stop_method_window);
    }
    if (config.app_stop_method_skip & 4) == 0 {
        total_ms += u64::from(config.app_stop_method_threads);
    }
    Duration::from_millis(total_ms)
}

fn report_stop_progress(
    status_handle: Option<&ServiceStatusHandle>,
    checkpoint: &mut u32,
    wait_hint: Duration,
) {
    if let Some(handle) = status_handle
        && let Err(error) = set_stop_pending_status(handle, *checkpoint, wait_hint)
    {
        warn!("Failed to report stop progress to the SCM: {error}");
    }
    *checkpoint += 1;
}

fn process_running(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

/// Escalating stop sequence: Ctrl-C, `WM_CLOSE`, `WM_QUIT`, `TerminateJobObject`.
///
/// Each step is skipped if the corresponding `AppStopMethodSkip` bit is set
/// or the process has already exited.
fn stop_child_process(
    status_handle: Option<&ServiceStatusHandle>,
    running_child: &mut RunningChild,
    config: &ServiceConfig,
) {
    let child_id = running_child.child.id();
    info!("Stopping child process with PID: {child_id}");
    let wait_hint = stop_wait_hint(config);
    let mut checkpoint = 1u32;

    if !process_running(&mut running_child.child) {
        info!("Child process already exited");
        return;
    }

    if !config.app_no_console && (config.app_stop_method_skip & 1) == 0 {
        report_stop_progress(status_handle, &mut checkpoint, wait_hint);
        send_console_ctrl_c(child_id);
        if wait_for_process_exit(&mut running_child.child, config.app_stop_method_console) {
            info!("Child process stopped after Ctrl-C");
            return;
        }
    }

    if (config.app_stop_method_skip & 2) == 0 && process_running(&mut running_child.child) {
        report_stop_progress(status_handle, &mut checkpoint, wait_hint);
        post_close_to_windows(child_id);
        if wait_for_process_exit(&mut running_child.child, config.app_stop_method_window) {
            info!("Child process stopped after WM_CLOSE");
            return;
        }
    }

    if (config.app_stop_method_skip & 4) == 0 && process_running(&mut running_child.child) {
        report_stop_progress(status_handle, &mut checkpoint, wait_hint);
        post_quit_to_threads(child_id);
        if wait_for_process_exit(&mut running_child.child, config.app_stop_method_threads) {
            info!("Child process stopped after WM_QUIT");
            return;
        }
    }

    if (config.app_stop_method_skip & 8) == 0 && process_running(&mut running_child.child) {
        report_stop_progress(status_handle, &mut checkpoint, wait_hint);
        info!("Terminating child job tree");
        if let Err(job_err) = running_child.job.terminate(1) {
            warn!("TerminateJobObject failed ({job_err}); falling back to TerminateProcess");
            if let Err(kill_err) = running_child.child.kill() {
                warn!("Failed to kill child process: {kill_err}");
            }
        }
        if wait_for_process_exit(&mut running_child.child, KILL_WAIT_MS) {
            info!("Child process terminated");
            return;
        }
    }

    if process_running(&mut running_child.child) {
        warn!(
            "Child process {child_id} is still running after the stop sequence; \
             closing the job object will terminate it"
        );
    }
}

fn send_console_ctrl_c(child_id: u32) {
    info!("Sending Ctrl-C to child process");
    unsafe {
        use windows::Win32::System::Console::{
            AllocConsole, AttachConsole, FreeConsole, GenerateConsoleCtrlEvent,
        };

        let _ = FreeConsole();
        if AttachConsole(child_id).is_ok() {
            if GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0).is_err() {
                warn!("Failed to send Ctrl-C event");
            }
            let _ = FreeConsole();
        } else {
            warn!("Failed to attach to child process console; skipping Ctrl-C");
        }
        let _ = AllocConsole();
    }
}

fn post_close_to_windows(child_id: u32) {
    info!("Sending WM_CLOSE to child process windows");
    unsafe {
        use windows::Win32::Foundation::{HWND, LPARAM, TRUE, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
        };
        use windows::core::BOOL;

        unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let target_pid = lparam.0 as u32;
            let mut window_pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&raw mut window_pid));
                if window_pid == target_pid {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            TRUE
        }

        let _ = EnumWindows(Some(enum_window_proc), LPARAM(child_id as isize));
    }
}

fn post_quit_to_threads(child_id: u32) {
    info!("Posting WM_QUIT to child process threads");
    unsafe {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

        let snapshot = match CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                warn!("Failed to snapshot threads for WM_QUIT: {error}");
                return;
            }
        };

        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        if Thread32First(snapshot, &raw mut entry).is_ok() {
            loop {
                if entry.th32OwnerProcessID == child_id {
                    let _ = PostThreadMessageW(entry.th32ThreadID, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                if Thread32Next(snapshot, &raw mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
}

/// Waits on the kernel process handle directly without polling sleeps.
fn wait_for_process_exit(child: &mut Child, timeout_ms: u32) -> bool {
    let clamped_ms = timeout_ms.min(INFINITE - 1);
    let exited =
        unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), clamped_ms) == WAIT_OBJECT_0 };
    if exited {
        let _ = child.try_wait();
    }
    exited
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> ServiceConfig {
        ServiceConfig {
            app_throttle: 1500,
            app_restart_delay: 0,
            ..Default::default()
        }
    }

    #[test]
    fn fast_failures_back_off_exponentially() {
        let config = test_config();
        let mut failures = 0;
        let fast_exit = Duration::from_millis(100);

        assert_eq!(
            restart_delay_duration(&config, fast_exit, &mut failures),
            Duration::from_secs(2)
        );
        assert_eq!(
            restart_delay_duration(&config, fast_exit, &mut failures),
            Duration::from_secs(4)
        );
        assert_eq!(
            restart_delay_duration(&config, fast_exit, &mut failures),
            Duration::from_secs(8)
        );
        assert_eq!(failures, 3);
    }

    #[test]
    fn backoff_is_capped_at_256_seconds() {
        let config = test_config();
        let mut failures = 20;
        assert_eq!(
            restart_delay_duration(&config, Duration::from_millis(1), &mut failures),
            Duration::from_secs(256)
        );
    }

    #[test]
    fn healthy_runtime_resets_failure_counter() {
        let mut config = test_config();
        config.app_restart_delay = 500;
        let mut failures = 5;

        let delay = restart_delay_duration(&config, Duration::from_secs(60), &mut failures);
        assert_eq!(delay, Duration::from_millis(500));
        assert_eq!(failures, 0);
    }

    #[test]
    fn zero_restart_delay_means_immediate_restart() {
        let config = test_config();
        let mut failures = 0;
        assert!(calculate_restart_delay(&config, Duration::from_secs(60), &mut failures).is_none());
    }

    #[test]
    fn shutdown_signal_wakes_immediately() {
        let signal = ShutdownSignal::new().unwrap();
        assert!(!signal.is_triggered());
        assert!(!signal.wait_timeout(Duration::from_millis(10)));
        signal.trigger();
        assert!(signal.is_triggered());
        assert!(signal.wait_timeout(Duration::from_secs(5)));
    }
}
