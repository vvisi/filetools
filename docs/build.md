# 从源码构建 FileTools

桌面端基于 Tauri 2。`frontend` 包含 React 和 TypeScript 界面，`crates/filetools-core` 处理文件与任务，`crates/filetools-tauri` 提供系统集成和应用命令，`src-tauri` 是桌面入口。

准备 Rust 1.90 或更高版本、Node.js、pnpm 10.14.0 和对应系统的 [Tauri 构建依赖](https://v2.tauri.app/start/prerequisites/)。在仓库根目录执行以下命令启动开发版。

```sh
pnpm install --frozen-lockfile
pnpm tauri:dev
```

## 验证和打包

- `pnpm verify` 检查前端、资源大小以及 Rust 工作区，包含单元测试、类型检查和 Clippy。
- `pnpm package:release` 在当前系统上验证并打包，产物位于 `artifacts/release/`。Windows 输出安装包和便携包，Linux x86_64 输出 DEB 与 AppImage。macOS 通用包需要两个 Apple 架构的 Rust 目标。
- `pnpm test:release-gate` 在 Windows 检查安装依赖验收规则。`release/aws-cli` 中的 AWS CLI 安装组件和许可文件是 Windows 构建依赖。

发布使用干净的工作树，版本由 `package.json`、Rust 清单、锁文件和 Tauri 配置共同确定。运行 `pnpm check:release-version` 检查一致性。Windows 构建时请使用不含个人信息的 Cargo 缓存目录，避免原生依赖记录个人路径。

## 在 GitHub Actions 构建

推送到 `main`、`ci/` 下的分支或推送 `v` 开头的版本标签，会触发 [Build FileTools](https://github.com/vvisi/filetools/actions/workflows/build.yml)。版本标签必须与源码中的版本一致，例如 `v1.0.4`。

重建旧版本时，在工作流页面选择 **Run workflow**，分支保留 `main`，在 `tag` 填写已有标签。留空时构建所选分支的当前提交。每个平台独立执行测试和打包。登录 GitHub 后，可在运行详情的 **Artifacts** 下载通过校验的平台产物，保留 7 天。

工作流仅生成测试用安装包、便携包和校验文件。Windows 构建没有本机更新签名，macOS 构建使用临时签名，未公证。正式更新仍由发布机器签名并分发，工作流不会修改 Releases。

## 签名与分发

Windows 发布机器使用当前用户的 DPAPI 保护签名私钥。构建脚本发现匹配的本机签名密钥时，会生成安装包签名和 `latest.json`。使用 `node scripts/verify-update.mjs <Windows发布目录>` 独立验证安装文件与签名版本。客户端只包含验证公钥。请保管好原签名密钥，更换密钥会影响已安装客户端的更新。

将同一版本的安装文件、签名、更新清单、发布清单和各平台的 SHA-256 校验文件上传到 GitHub 源码仓库和内网 GitLab 的 `v<版本>` 发布中。GitLab 使用当前项目的通用包 `release-assets/v<版本>/<文件名>`，为每个文件设置同名发布下载路径 `/<文件名>`。内网客户端需能匿名读取这些发布附件。地址建议使用 HTTPS，仅允许私有 IPv4 地址使用 HTTP。

客户端按用户选定的来源构造下载地址。两处使用相同的更新清单，内网客户端不会按清单中的 GitHub 链接跳转。GitHub CLI 处理私有仓库身份验证。应用不要求输入访问令牌。首次启动可通过进程环境变量 `FILETOOLS_GITLAB_PROJECT_API` 预设内网项目，或通过 `FILETOOLS_UPDATE_BASE_URL` 指定 HTTPS 镜像。保存的本机选项优先。示例配置见 [filetools.example.env](../filetools.example.env)。
