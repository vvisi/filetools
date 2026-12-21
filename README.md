<img src="frontend/public/filetools.svg" width="72" alt="" />

# FileTools

FileTools 是一款面向 Windows、Linux 和 macOS 的桌面文件工具。你可以在本机目录之间复制文件，把新增资料同步到华为云 OBS，也可以直接在存储桶里查找、整理和下载文件。

[下载最新版本](https://github.com/vvisi/filetools/releases/latest) · [传输与连接指南](docs/usage.md) · [从源码构建](docs/build.md)

## 可以用它做什么

| 场景 | 操作 |
| --- | --- |
| 把一批照片备份到 OBS | 在「传输中心」选好源目录和目标位置，使用同步传输变更文件。下次备份可以沿用原来的路径。 |
| 从大量文件中找出需要的资料 | 在「资源浏览器」进入指定存储桶，按名称搜索当前目录，批量下载选中的文件或文件夹。 |
| 核对两个本机目录 | 复制时，同名同大小的文件会逐块比对。内容相同就跳过，有差异才写入并替换目标。 |
| 排查中断的传输 | 在「任务历史」按状态、文件名或路径筛选，查看失败原因，再重试失败项。 |
| 检查云端图片 | 选择一个子目录进行完整性扫描，查看疑似异常文件并导出结果。扫描中断后可以继续。 |

## 下载与安装

在仓库的 **Releases / 发布** 页面展开附件，按系统选择一个文件。GitHub 私有仓库需要先登录有读取权限的账号。使用内网的用户可直接从 GitLab 项目下载相同版本。

| 系统 | 选择的文件 | 安装方法 |
| --- | --- | --- |
| Windows 10 / 11 x64 | `_x64-setup.exe` | 运行安装程序。建议需要自动升级的用户选择此版本。 |
| Windows 便携版 | `-windows-portable.zip` | 解压到可写目录，运行 `FileTools.exe`。保留同目录下的配套文件。 |
| Linux x86_64 | `_amd64.deb` 或 `_amd64.AppImage` | Debian、Ubuntu 可安装 DEB。使用 AppImage 时先赋予执行权限。 |
| macOS 12 及以上 | `_universal.dmg` | 打开磁盘映像，将 FileTools 拖入「应用程序」。同时支持 Intel 和 Apple 芯片。 |

Windows 需要 WebView2。Linux 需要 WebKitGTK 4.1、GTK 3 和 Ayatana AppIndicator。macOS 包未经过 Apple Developer ID 签名和公证，系统可能拦截首次启动。下载后可用同一发布页的 `SHA256SUMS` 文件核对完整性。

## 第一次使用

**只处理本机文件**可以直接进入「传输中心」，选择复制、源目录和目标目录。建议先用一个小目录试传，检查目标位置和任务记录。复制或同步可能覆盖目标中的同名文件。

**连接 OBS** 可按下面三步操作。

1. 打开「设置」检查 AWS CLI v2，最低版本为 2.36.34。Windows 包附带安装组件，Linux 和 macOS 请先[安装 AWS CLI](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html)。
2. 添加并选中连接配置，填写服务端点、区域和默认存储桶。可复用已有 AWS 配置档或使用系统凭据存储。
3. 打开「资源浏览器」，确认能看到默认桶中的目录，再开始上传或下载。浏览器从指定桶开始，无需列出账号中的全部存储桶。

## 选择更新来源

首次打开 **设置 → 软件更新**，选择一个来源，点击「保存并检查」。更新来源保存在本机。没有指定来源时，应用不会主动检查更新。连接失败时不会自动切换到另一个网络。

- **外网 · GitHub** 直接使用 [vvisi/filetools](https://github.com/vvisi/filetools) 源码仓库的 Releases。安装 [GitHub CLI](https://cli.github.com/)，运行 `gh auth login` 登录有仓库读取权限的账号，然后重启 FileTools。
- **内网 · GitLab** 填写管理员提供的项目 API 地址，格式为 `https://gitlab.example.org/api/v4/projects/42`。末尾是数字项目 ID。请勿在地址中附加账号、密码或访问令牌。

Windows 安装版启用自动更新后，会在任务空闲时下载并校验安装包和版本签名，退出时安装。也可以选择「安装并重启」。Windows 便携版、Linux 和 macOS 会提示新版本，可复制下载地址后在浏览器中完成升级。使用 GitHub 下载时，浏览器也需要登录有权限的账号。

使用 1.0.1 及更早版本的用户，请先手动安装最新版，再选择更新来源。
