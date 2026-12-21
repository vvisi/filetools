## FileTools 1.0.3

修复大目录同步完成后总大小偏大的问题。传输中心按源文件清单统计总大小，每个文件重试成功后只计入一次已传输量。跳过或失败的文件仍计入源文件总大小。

- 对于能确认所有源文件均已上传的旧版本地到 OBS 同步任务，打开历史记录时自动校正偏大的总量，无需重新上传。
- 新建的大目录上传任务会在成功文件的详情中显示文件大小。

### 下载与升级

- **Windows x64** 安装版使用 `FileTools_1.0.3_x64-setup.exe`。已安装 1.0.2 的用户可在「设置 → 软件更新」检查更新。便携版使用 `FileTools-1.0.3-windows-portable.zip`。
- **Linux x86_64** 可选择 `FileTools_1.0.3_amd64.deb` 或 `FileTools_1.0.3_amd64.AppImage`。
- **macOS 12 及以上** 使用 `FileTools_1.0.3_universal.dmg`，支持 Intel 和 Apple 芯片。此包采用临时签名，未经过 Apple Developer ID 签名或公证。

Windows 便携版、Linux、macOS 以及 1.0.1 和更早版本的用户请手动安装。
