# NSSM-RS 日志功能说明

## 概述

NSSM-RS 提供分级日志、敏感参数自动脱敏以及加固的服务运行时日志文件管理，便于排查服务启动、崩溃退避与优雅停机过程。

## 日志级别与命令行选项

1. **ERROR** — 错误信息（始终输出）
2. **WARN** — 警告信息（CLI 模式默认级别）
3. **INFO** — 运行状态消息（通过 `-v` / `--verbose` 启用；服务运行模式默认启用）
4. **DEBUG** — 详细调试消息（通过 `-d` / `--debug` 启用）

也可通过环境变量 `RUST_LOG` 精确控制：

```powershell
$env:RUST_LOG = "debug"
nssm-rs list
```

## 日志输出格式

所有日志均包含本地时间戳、级别及源码文件行号：

```text
[2026-12-25 16:30:00 INFO src/main.rs:20] NSSM-RS starting up...
[2026-12-25 16:30:00 INFO src/main.rs:21] Version: 0.6.0
[2026-12-25 16:30:00 INFO src/main.rs:101] Setting parameter 'AppEnvironmentExtra' = 'API_KEY=<redacted>' for service 'MyService'
[2026-12-25 16:30:00 INFO src/main.rs:27] Operation completed successfully
```

## 日志输出位置与安全机制

### 1. CLI 管理模式
- 运行日志输出至标准输出（`stdout`），最终错误摘要同步输出至标准错误（`stderr`）。
- 涉及 `AppEnvironment`、`AppEnvironmentExtra` 与 `ObjectName` 密码的参数值在日志中自动脱敏为 `<redacted>` / `<password-redacted>`。

### 2. Windows 服务运行模式（`run`）
- 服务模式下，进程运行在 Session 0，自身诊断日志（子进程 PID、退出码、运行时长、退避等待与停机阶段）写入：
  `%ProgramData%\nssm-rs\logs\<服务名>.log`
- **目录权限加固**：`%ProgramData%\nssm-rs\logs` 使用受保护的 SDDL DACL 创建，仅允许 `SYSTEM`、`Administrators`（以及内置服务账户 `LocalService` / `NetworkService`）写入，防止低权限普通用户抢注目录或植入符号链接/挂载点（Reparse Point）。
- **自动大小轮转**：当单个服务诊断日志超过 **5 MiB** 时，下次启动会自动轮转为 `<服务名>.log.1`，避免长期运行占满磁盘。
- **被托管应用输出轮转**：被托管子进程自身的 `AppStdout` / `AppStderr` 可通过 `AppRotateFiles`、`AppRotateOnline`、`AppRotateBytes` 与 `AppRotateSeconds` 独立配置按大小或时间自动轮转。
