# GitHub Actions 工作流说明

本项目包含两个加固的 GitHub Actions 工作流，用于持续集成检查与自动化版本发布。

## 工作流文件

### 1. 构建与静态检查工作流 (`.github/workflows/build.yml`)

- **触发条件**：推送或 Pull Request 至 `main`、`master`、`develop` 分支
- **权限控制**：最小只读权限 (`permissions: contents: read`)
- **执行步骤**：
  1. 代码格式检查：`cargo fmt --all -- --check`
  2. 静态质量检查：`cargo clippy --locked --all-targets --all-features -- -D warnings`
  3. Release 编译验证：`cargo build --release --locked`
  4. 测试套件验证：`cargo test --release --locked`
  5. 上传构建产物：`target/release/nssm-rs.exe`（保留 7 天）

### 2. 发布工作流 (`.github/workflows/release.yml`)

- **触发条件**：
  - 推送以 `v` 开头的语义化版本标签（如 `v0.5.2`）
  - 手动触发 (`workflow_dispatch`) 并输入合法版本标签
- **权限控制**：构建任务仅 `contents: read`，发布任务按需授予 `contents: write`
- **执行步骤**：
  1. 在 `windows-latest` 上执行 `cargo fmt`、`cargo clippy`、`cargo test --release --locked` 与 `cargo build --release --locked`
  2. 打包 `nssm-rs.exe`、`README.md`、`USAGE.md`、`LOGGING.md` 为 `nssm-rs-windows-x64.zip`
  3. 在 `ubuntu-latest` 上通过环境变量安全校验版本标签格式，调用 `git-cliff`（基于 `cliff.toml`）生成变更日志，并创建 GitHub Release 上传压缩包

## 发布新版本流程

1. 更新 `Cargo.toml` 版本号并运行 `cargo test` 更新 `Cargo.lock`。
2. 使用 [Conventional Commits](https://www.conventionalcommits.org/) 规范提交代码（`feat:`、`fix:`、`perf:`、`refactor:`、`docs:`、`test:`、`chore:`）。
3. 创建并推送版本标签：
   ```powershell
   git tag v0.6.0
   git push origin v0.6.0
   ```
   或在 GitHub Actions 页面手动运行 **Release** 工作流。
