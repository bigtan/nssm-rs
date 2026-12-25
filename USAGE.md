# NSSM-RS 使用示例

## 基本用法

### 1. 安装服务

```powershell
# 安装一个简单服务（建议将二进制放在受管理员保护的目录，如 C:\Program Files）
nssm-rs install MyWebServer "C:\Program Files\MyApp\server.exe" --port 8080 --config "C:\Program Files\MyApp\prod.json"

# 安装带尾部反斜杠路径参数的服务（自动按 CommandLineToArgvW 规则安全转义）
nssm-rs install Clash "C:\Program Files\Clash\clash.exe" -d "C:\Program Files\Clash\"
```

### 2. 配置服务

```powershell
# 设置显示名称与描述
nssm-rs set MyWebServer DisplayName "My Production Web Server"
nssm-rs set MyWebServer Description "Managed by nssm-rs"

# 设置启动类型与服务依赖项
nssm-rs set MyWebServer Start SERVICE_AUTO_START
nssm-rs set MyWebServer DependOnService Tcpip EventLog

# 以最小权限内置服务账户运行（推荐替代默认 LocalSystem）
nssm-rs set MyWebServer ObjectName "NT AUTHORITY\NetworkService"

# 设置工作目录、优先级与 CPU 亲和性
nssm-rs set MyWebServer AppDirectory "C:\Program Files\MyApp"
nssm-rs set MyWebServer AppPriority HIGH_PRIORITY_CLASS
nssm-rs set MyWebServer AppAffinity "0,1"

# 设置额外环境变量（支持传入多项，传 "" 清空）
nssm-rs set MyWebServer AppEnvironmentExtra RUST_LOG=info "DATA_DIR=C:\ProgramData\MyApp"

# 设置标准输出/错误重定向与在线日志轮转
nssm-rs set MyWebServer AppStdout "C:\ProgramData\MyApp\logs\stdout.log"
nssm-rs set MyWebServer AppStderr "C:\ProgramData\MyApp\logs\stderr.log"
nssm-rs set MyWebServer AppRotateFiles 1
nssm-rs set MyWebServer AppRotateOnline 1
nssm-rs set MyWebServer AppRotateBytes 10485760   # 10 MiB 轮转
nssm-rs set MyWebServer AppRotateSeconds 86400    # 24 小时轮转

# 设置崩溃节流与重启策略
nssm-rs set MyWebServer AppExitAction Restart
nssm-rs set MyWebServer AppThrottle 2000
nssm-rs set MyWebServer AppRestartDelay 1000
```

### 3. 服务启停与状态查询

```powershell
nssm-rs start MyWebServer
nssm-rs status MyWebServer
nssm-rs restart MyWebServer
nssm-rs stop MyWebServer

# 列出所有由 nssm-rs 托管的 Windows 服务
nssm-rs list
```

### 4. 读取与重置配置

`get` 直接输出纯参数值，便于 PowerShell / CMD 脚本直接捕获变量：

```powershell
$appPath = nssm-rs get MyWebServer Application
nssm-rs get MyWebServer AppParameters
nssm-rs get MyWebServer ObjectName
nssm-rs get MyWebServer DependOnService

# 重置单个参数到默认值（DisplayName 会重置回服务名）
nssm-rs reset MyWebServer AppThrottle
nssm-rs reset MyWebServer DisplayName
```

### 5. 删除服务

```powershell
# 交互式确认删除
nssm-rs remove MyWebServer

# 自动化脚本中跳过确认直接删除（非交互式标准输入下必须传入 --confirm）
nssm-rs remove MyWebServer --confirm
```

## 高级配置

### 停止阶段与超时控制

`AppStopMethod` 为跳过停止阶段的位掩码（`0` = 启用全部阶段，`1` = 跳过 Ctrl+C，`2` = 跳过 `WM_CLOSE`，`4` = 跳过向线程投递 `WM_QUIT`，`8` = 跳过 `TerminateJobObject` 强制终止进程树）：

```powershell
nssm-rs set MyWebServer AppStopMethod 0
nssm-rs set MyWebServer AppStopMethod_Console 3000
nssm-rs set MyWebServer AppStopMethod_Window 3000
nssm-rs set MyWebServer AppStopMethod_Threads 3000
```

### 无控制台模式

对于后台无控制台或 GUI 程序，启用 `AppNoConsole` 将跳过 `AllocConsole` 并以 `CREATE_NO_WINDOW` 启动子进程：

```powershell
nssm-rs set MyWebServer AppNoConsole 1
```

## 故障排除

1. **权限问题**：安装、修改与启停服务需以管理员（Administrator）身份运行终端。
2. **安全建议**：若以默认 `LocalSystem` 运行服务，请确保 `nssm-rs.exe` 与目标可执行文件位于仅管理员可写的目录（如 `C:\Program Files`），切勿放在 `%TEMP%` 或普通用户目录下；或通过 `ObjectName` 降权至 `NT AUTHORITY\LocalService` / `NetworkService`。
3. **诊断日志**：检查 `%ProgramData%\nssm-rs\logs\<服务名>.log` 以及配置的 `AppStdout` / `AppStderr` 日志文件。
