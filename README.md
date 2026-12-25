# NSSM-RS

A Rust implementation of NSSM (Non-Sucking Service Manager) — a lightweight, safe tool to run and supervise any executable or script as a Windows service.

## Features

- **Full Service Management**: Install (with atomic rollback), remove, start, stop, restart, query, and list Windows services
- **Parameter Configuration**: Set, get, and reset service parameters compatible with original NSSM
- **Zero-Overhead Kernel Supervision**: Event-driven Win32 handle waiting (0% idle CPU polling, sub-millisecond crash/stop detection) and Job Object process-tree cleanup
- **I/O Redirection & Log Rotation**: Direct kernel file redirection plus offline and live (`AppRotateOnline`) size/time log rotation
- **Security Hardening**: Protected SDDL DACLs on service logs, symbolic-link / reparse-point rejection, secret redaction in logs, and support for least-privilege service accounts (`ObjectName`)
- **Custom Program Icon**: Embedded Windows executable resource metadata and icon

## Logging Features

NSSM-RS includes structured operational logging:

- **Log Levels**: `ERROR`, `WARN` (default for CLI), `INFO` (`-v` / `--verbose`), `DEBUG` (`-d` / `--debug`)
- **Environment Variable Support**: Standard `RUST_LOG` filtering
- **Secret Redaction**: Sensitive values (`AppEnvironment`, `AppEnvironmentExtra`, `ObjectName` passwords) are automatically redacted in logs
- **Hardened Service Runtime Logs**: When running as a Windows service, runtime diagnostics are written to `%ProgramData%\nssm-rs\logs\<service>.log` (protected DACL, automatic 5 MiB rotation to `<service>.log.1`)

For detailed logging documentation, see [LOGGING.md](LOGGING.md).

## Quick Start

1. **Build the project**:
   ```powershell
   cargo build --release
   ```

2. **Install a service** (requires Administrator privileges):
   ```powershell
   nssm-rs install MyService "C:\Program Files\MyApp\app.exe" --port 8080
   ```

3. **Start and inspect the service**:
   ```powershell
   nssm-rs start MyService
   nssm-rs status MyService
   ```

## Commands

### Service Management
- `install <service_name> <application> [arguments...]` — Install a new service
- `remove <service_name> [--confirm]` — Stop and remove a service (`--confirm` required in non-interactive scripts)
- `start <service_name>` — Start a service and wait for `RUNNING`
- `stop <service_name>` — Stop a service gracefully and wait for `STOPPED`
- `restart <service_name>` — Restart a service
- `status <service_name>` — Query current SCM service status
- `list` — List services managed by `nssm-rs`

### Configuration
- `set <service_name> <parameter> <value...>` — Set a service parameter
- `get <service_name> <parameter>` — Print raw parameter value (script-friendly)
- `reset <service_name> <parameter>` — Reset a parameter to its default value

## Supported Parameters

### Application & SCM Settings
- `Application` — Path to the application executable
- `AppDirectory` — Working directory (defaults to application directory)
- `AppParameters` — Command-line arguments (multiple arguments are quoted according to `CommandLineToArgvW` rules and joined; `""` clears)
- `DisplayName` — Windows service display name
- `Description` — Windows service description
- `Start` — Startup type (`SERVICE_AUTO_START`, `SERVICE_DEMAND_START`, `SERVICE_DISABLED`)
- `ObjectName` — Service logon account (`LocalSystem`, `NT AUTHORITY\LocalService`, `NT AUTHORITY\NetworkService`, `NT SERVICE\<Name>`, or `<user> <password>`)
- `DependOnService` — Service dependencies (accepts multiple service names; `""` clears)

### Process Control
- `AppPriority` — Process priority (`REALTIME_PRIORITY_CLASS`, `HIGH_PRIORITY_CLASS`, `ABOVE_NORMAL_PRIORITY_CLASS`, `NORMAL_PRIORITY_CLASS`, `BELOW_NORMAL_PRIORITY_CLASS`, `IDLE_PRIORITY_CLASS`)
- `AppAffinity` — CPU core affinity specification (e.g. `0,2,4-7` or `All`)
- `AppNoConsole` — Run without allocating a console (`0`/`1`, sets `CREATE_NO_WINDOW`)

### I/O Redirection & Log Rotation
- `AppStdout` — Redirect child `stdout` to a file
- `AppStderr` — Redirect child `stderr` to a file
- `AppStdin` — Redirect child `stdin` from a file
- `AppRotateFiles` — Enable output file rotation (`0`/`1`)
- `AppRotateOnline` — Rotate output files while the child is running (`0`/`1`)
- `AppRotateBytes` — Size threshold in bytes before rotation (default `1048576`, 64-bit supported)
- `AppRotateSeconds` — Age/interval threshold in seconds before rotation (default `86400`)

### Environment
- `AppEnvironment` — Replace the entire child environment block with the given `KEY=VALUE` entries (`""` clears)
- `AppEnvironmentExtra` — Add or override `KEY=VALUE` entries in the inherited service environment (`""` clears)

### Restart Behavior
- `AppExitAction` — Action when the child exits (`Restart`, `Ignore`, `Exit`)
- `AppRestartDelay` — Delay before restarting a healthy exit (milliseconds)
- `AppThrottle` — Minimum runtime threshold (milliseconds); faster exits trigger $2^n$s exponential backoff up to 256s

### Stop Methods
- `AppStopMethod` — Bitmask of stop stages to skip (`1` = Ctrl+C, `2` = `WM_CLOSE`, `4` = `WM_QUIT`, `8` = job termination)
- `AppStopMethod_Console` — Console Ctrl+C wait timeout (milliseconds, default `1500`)
- `AppStopMethod_Window` — Window `WM_CLOSE` wait timeout (milliseconds, default `1500`)
- `AppStopMethod_Threads` — Thread `WM_QUIT` wait timeout (milliseconds, default `1500`)

## Architecture

NSSM-RS operates in two modes within a single binary:

1. **Management Mode**: CLI subcommands (`install`, `set`, `start`, `stop`, `list`, etc.) configure Windows SCM and `HKLM\SYSTEM\CurrentControlSet\Services\<Name>\Parameters`.
2. **Service Mode**: Windows SCM launches `nssm-rs.exe run <Name>`, which places the target application inside a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job Object, supervises it via Win32 kernel handle waits, and executes a 4-stage graceful stop sequence:
   1. Console `CTRL_C_EVENT`
   2. Window `WM_CLOSE`
   3. Thread `WM_QUIT`
   4. `TerminateJobObject` (terminating the entire child and grandchild process tree before joining I/O pipes)

## Requirements

- Windows 10 / 11 or Windows Server 2016+
- Administrator privileges for service installation and control
- **Rust 1.85+** (Rust Edition 2024) for building from source

## Build Optimization

Release builds (`cargo build --release`) are configured for minimal footprint in long-running service deployments:
- `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`

## Documentation

- [USAGE.md](USAGE.md) — Detailed command and scenario examples
- [LOGGING.md](LOGGING.md) — CLI and service runtime logging reference
- [GITHUB_ACTIONS.md](GITHUB_ACTIONS.md) — CI and release workflow reference

## License

MIT License.
