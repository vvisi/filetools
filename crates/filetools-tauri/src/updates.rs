//! Resolve update sources locally. The feed never controls where installer bytes are fetched.
use crate::{AdapterService, CommandError, CommandResult, RuntimeState, SessionEnvelope};
use base64::{engine::general_purpose::STANDARD, Engine};
use parking_lot::Mutex;
use semver::Version;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::io::Write;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tauri::{Manager, State, Url, WebviewWindow};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_util::sync::CancellationToken;

const GITHUB_REPO: &str = "github.com/vvisi/filetools";
const FEED: &str = "latest.json";
const FEED_LIMIT: usize = 128 * 1024;
const INSTALLER_LIMIT: usize = 256 * 1024 * 1024;

fn error(message: &str) -> CommandError {
    CommandError {
        code: "FT_APP_UPDATE".into(),
        message: message.into(),
        retryable: true,
    }
}

fn installed() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
        && std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").is_file())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum UpdateSource {
    Github,
    Gitlab { project: String },
    Mirror,
}

#[derive(Deserialize)]
pub struct SourceRequest {
    session: SessionEnvelope,
    source: UpdateSource,
}

fn source_file(window: &WebviewWindow) -> CommandResult<PathBuf> {
    window
        .path()
        .app_local_data_dir()
        .map(|dir| dir.join("update-source.json"))
        .map_err(|_| error("无法读取更新设置目录。"))
}

fn read_source(path: &Path) -> CommandResult<Option<UpdateSource>> {
    let source = match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map(Some)
            .map_err(|_| error("更新来源无效，请重新设置。")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::env::var_os("FILETOOLS_UPDATE_BASE_URL").is_some() {
                return Ok(Some(UpdateSource::Mirror));
            }
            Ok(std::env::var("FILETOOLS_GITLAB_PROJECT_API")
                .ok()
                .map(|project| UpdateSource::Gitlab { project }))
        }
        Err(_) => Err(error("无法读取本机更新设置。")),
    }?;
    if let Some(UpdateSource::Gitlab { project }) = &source {
        if parse_project(project).is_none() {
            return Err(error("内网更新地址无效，请重新设置。"));
        }
    }
    Ok(source)
}

fn save_source(path: &Path, source: &UpdateSource) -> CommandResult<()> {
    Channel::resolve(source)?;
    let failed = |_| error("无法保存本机更新设置。");
    fs::create_dir_all(path.parent().unwrap()).map_err(failed)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(failed)?;
    serde_json::to_writer(&mut file, source).map_err(|_| error("更新来源无效。"))?;
    file.as_file().sync_all().map_err(failed)?;
    file.persist(path).map_err(|e| failed(e.error))?;
    Ok(())
}

#[tauri::command]
pub fn get_update_source(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    session: SessionEnvelope,
) -> CommandResult<Option<UpdateSource>> {
    state.service.authenticate(window.label(), &session)?;
    read_source(&source_file(&window)?)
}

#[tauri::command]
pub fn save_update_source(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    updates: State<'_, UpdateState>,
    payload: SourceRequest,
) -> CommandResult<()> {
    state
        .service
        .authenticate(window.label(), &payload.session)?;
    let mut pending = updates.0.lock();
    pending.discard();
    save_source(&source_file(&window)?, &payload.source)?;
    Ok(())
}

fn parse_project(value: &str) -> Option<Url> {
    if value.contains(['@', '?', '#', '\\']) || value.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(value.trim_end_matches('/')).ok()?;
    let project = url.path().strip_prefix("/api/v4/projects/")?;
    let private_http = url.scheme() == "http"
        && url
            .host_str()?
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_private());
    if !(url.scheme() == "https" || private_http)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !project
            .parse::<u64>()
            .is_ok_and(|id| id > 0 && id.to_string() == project)
    {
        return None;
    }
    Some(url)
}

fn gitlab_redirect(project: &Url, destination: &Url, filename: &str) -> bool {
    let Some(path) = destination.path().strip_prefix(project.path()) else {
        return false;
    };
    let asset = if let Some(release) = path.strip_prefix("/releases/v") {
        release.split_once("/downloads/")
    } else {
        path.strip_prefix("/packages/generic/release-assets/v")
            .and_then(|path| path.split_once('/'))
    };
    let Some((version, name)) = asset else {
        return false;
    };
    valid_version(version)
        && name == filename
        && destination.origin() == project.origin()
        && destination.username().is_empty()
        && destination.password().is_none()
        && destination.query().is_none()
        && destination.fragment().is_none()
}

fn gitlab_redirects(project: Url) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        let previous = attempt.previous();
        let name = previous
            .first()
            .and_then(|url| url.path().rsplit('/').next());
        if previous.len() <= 2
            && name.is_some_and(|filename| gitlab_redirect(&project, attempt.url(), filename))
        {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

fn update_mirror(value: &str) -> CommandResult<Url> {
    let invalid = || error("更新站点配置无效，请使用不带账户信息的安全网址。");
    let base = Url::parse(&format!("{}/", value.trim_end_matches('/'))).map_err(|_| invalid())?;
    if base.scheme() != "https"
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(base)
}

fn mirror_file(base: &Url, name: &str) -> CommandResult<Url> {
    base.join(name).map_err(|_| error("更新站点配置无效。"))
}

fn installer_name(version: &str) -> String {
    format!("FileTools_{version}_x64-setup.exe")
}

pub fn installer_url(version: &str) -> String {
    format!(
        "https://{GITHUB_REPO}/releases/download/v{version}/{}",
        installer_name(version)
    )
}

fn valid_version(version: &str) -> bool {
    Version::parse(version).is_ok_and(|v| v.pre.is_empty() && v.build.is_empty())
}

#[derive(Debug, Clone)]
enum Channel {
    Github,
    Gitlab(Url),
    Mirror(Url),
}

impl Channel {
    fn resolve(source: &UpdateSource) -> CommandResult<Self> {
        match source {
            UpdateSource::Github => Ok(Self::Github),
            UpdateSource::Gitlab { project } => parse_project(project).map(Self::Gitlab)
                .ok_or_else(|| error("请输入 GitLab 项目 API 地址，使用数字项目 ID，且不要包含登录信息、参数或片段。")),
            UpdateSource::Mirror => {
                let value = std::env::var("FILETOOLS_UPDATE_BASE_URL").map_err(|_| error("请先配置 HTTPS 镜像地址。"))?;
                update_mirror(&value).map(Self::Mirror)
            }
        }
    }

    fn asset(&self, version: &str, name: &str) -> CommandResult<String> {
        match self {
            Self::Github => Ok(format!(
                "https://{GITHUB_REPO}/releases/download/v{version}/{name}"
            )),
            Self::Gitlab(api) => Ok(format!("{api}/releases/v{version}/downloads/{name}")),
            Self::Mirror(base) => Ok(mirror_file(base, name)?.to_string()),
        }
    }

    async fn fetch(&self, version: Option<&str>) -> CommandResult<Vec<u8>> {
        let (name, limit, seconds) = match version {
            Some(v) => (installer_name(v), INSTALLER_LIMIT, 900),
            None => (FEED.to_string(), FEED_LIMIT, 30),
        };
        let timeout = Duration::from_secs(seconds);
        let client = reqwest::Client::builder().timeout(timeout);
        let (client, url) = match self {
            Self::Github => {
                return tokio::time::timeout(timeout, github_download(version, &name, limit))
                    .await
                    .map_err(|_| error("GitHub 下载超时，请检查网络后重试。"))?;
            }
            Self::Gitlab(api) => {
                let url = match version {
                    Some(v) => self.asset(v, &name)?,
                    None => format!("{api}/releases/permalink/latest/downloads/{FEED}"),
                };
                let client = if api.scheme() == "http" {
                    client.no_proxy()
                } else {
                    client
                };
                (client.redirect(gitlab_redirects(api.clone())), url)
            }
            Self::Mirror(base) => (
                client.https_only(true),
                mirror_file(base, &name)?.to_string(),
            ),
        };
        let failed = |_| error("无法读取更新，请检查网络、更新来源和下载权限。");
        let mut response = client
            .build()
            .map_err(failed)?
            .get(url)
            .send()
            .await
            .map_err(failed)?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|v| v > limit as u64)
        {
            return Err(error("更新文件不可用，请检查项目地址和发布状态。"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if chunk.len() > limit - bytes.len() {
                return Err(error("更新文件过大。"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

// Delegate private-repository authentication to the user's GitHub CLI. No token enters the webview.
async fn github_download(
    version: Option<&str>,
    name: &str,
    limit: usize,
) -> CommandResult<Vec<u8>> {
    let executable = if cfg!(windows) { "gh.exe" } else { "gh" };
    let path = std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(executable))
                .find(|file| file.is_file())
        })
        .ok_or_else(|| error("请安装 GitHub CLI，运行 gh auth login 登录并重启 FileTools。"))?;
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.args([
        "release",
        "download",
        "--repo",
        GITHUB_REPO,
        "--pattern",
        name,
        "--output",
        "-",
    ]);
    if let Some(v) = version {
        cmd.arg(format!("v{v}"));
    }
    let failed =
        |_| error("GitHub 下载失败，请检查网络、gh auth login 登录状态和源码仓库读取权限。");
    let mut child = cmd
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(failed)?;
    if bytes.len() > limit {
        return Err(error("更新文件过大。"));
    }
    if !child.wait().await.map_err(failed)?.success() {
        return Err(error(
            "无法从 GitHub 下载，请检查网络、gh auth login 登录状态和源码仓库读取权限。",
        ));
    }
    Ok(bytes)
}

#[derive(Clone)]
struct Release {
    channel: Channel,
    version: String,
    signature: String,
}

fn parse_release(
    data: &[u8],
    channel: Channel,
    current: &Version,
) -> CommandResult<Option<Release>> {
    let invalid = || error("更新清单中的版本、签名或安装包地址无效。");
    let feed: serde_json::Value = serde_json::from_slice(data).map_err(|_| invalid())?;
    let version = feed["version"].as_str().ok_or_else(invalid)?;
    if !valid_version(version) {
        return Err(invalid());
    }
    if Version::parse(version).map_err(|_| invalid())? <= *current {
        return Ok(None);
    }
    let file = &feed["platforms"]["windows-x86_64"];
    let signature = file["signature"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    if file["url"] != installer_url(version) {
        return Err(invalid());
    }
    Ok(Some(Release {
        channel,
        version: version.into(),
        signature: signature.into(),
    }))
}

fn verify_installer(bytes: &[u8], version: &str, signature: &str) -> CommandResult<()> {
    let invalid = || error("安装包或版本签名校验失败，已停止更新。");
    let decode = |text: &str| {
        String::from_utf8(STANDARD.decode(text).map_err(|_| invalid())?).map_err(|_| invalid())
    };
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../src-tauri/tauri.conf.json"))
            .map_err(|_| invalid())?;
    let key = decode(
        config["plugins"]["updater"]["pubkey"]
            .as_str()
            .ok_or_else(invalid)?,
    )?;
    let key = minisign_verify::PublicKey::decode(&key).map_err(|_| invalid())?;
    let signature =
        minisign_verify::Signature::decode(&decode(signature)?).map_err(|_| invalid())?;
    key.verify(bytes, &signature, false)
        .map_err(|_| invalid())?;
    if !bytes.starts_with(b"MZ")
        || signature.trusted_comment()
            != format!("file:{}\tversion:{version}", installer_name(version))
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(windows)]
fn install_nsis(bytes: &[u8], restart: bool) -> std::io::Result<()> {
    // FileTools ships only a current-user NSIS installer. Keep its update and restart switches.
    let mut file = tempfile::Builder::new()
        .prefix("FileTools-")
        .suffix(".exe")
        .tempfile()?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let path = file.into_temp_path();
    let mut setup = std::process::Command::new(&path);
    setup.args(["/P", "/UPDATE"]);
    if restart {
        setup.arg("/R");
    }
    setup.spawn()?;
    std::process::exit(0);
}

#[cfg(not(windows))]
fn install_nsis(_: &[u8], _: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[derive(Default)]
pub struct UpdateState(Mutex<Pending>);
#[derive(Default)]
struct Pending {
    release: Option<Release>,
    bytes: Option<Arc<[u8]>>,
    on_exit: bool,
    request: CancellationToken,
}

impl Pending {
    fn start_request(&mut self) -> CancellationToken {
        self.request.cancel();
        self.request = CancellationToken::new();
        self.request.clone()
    }

    fn discard(&mut self) {
        self.request.cancel();
        *self = Self::default();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    portable_url: Option<String>,
    version: Option<String>,
    installed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRequest {
    session: SessionEnvelope,
    version: String,
    #[serde(default)]
    on_exit: bool,
}

impl UpdateState {
    fn install(&self, service: &AdapterService, version: Option<&str>) -> CommandResult<()> {
        let bytes = {
            let mut state = self.0.lock();
            // A busy manual attempt must preserve an already scheduled exit update.
            if version.is_none() && !std::mem::take(&mut state.on_exit) {
                return Ok(());
            }
            let Some((release, bytes)) = state.release.as_ref().zip(state.bytes.as_ref()) else {
                return Err(error("请重新检查更新。"));
            };
            if !installed() || version.is_some_and(|v| v != release.version) {
                return Err(error("当前版本不适用，请重新检查更新。"));
            }
            Arc::clone(bytes)
        };
        service
            .with_idle_install(|| install_nsis(&bytes, version.is_some()))?
            .ok_or_else(|| CommandError {
                code: "FT_APP_UPDATE_BUSY".into(),
                message: "任务或扫描仍在运行，结束后即可安装。".into(),
                retryable: true,
            })?
            .map_err(|_| error("无法启动安装程序，请稍后重试。"))
    }
    pub fn install_on_exit(&self, service: &AdapterService) -> CommandResult<()> {
        self.install(service, None)
    }
}

#[tauri::command]
pub async fn check_app_update(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    updates: State<'_, UpdateState>,
    session: SessionEnvelope,
) -> CommandResult<UpdateInfo> {
    state.service.authenticate(window.label(), &session)?;
    let (request, channel) = {
        let mut pending = updates.0.lock();
        if pending.bytes.is_some() {
            return Ok(UpdateInfo {
                portable_url: None,
                version: pending.release.as_ref().map(|r| r.version.clone()),
                installed: installed(),
            });
        }
        pending.release = None;
        let source =
            read_source(&source_file(&window)?)?.ok_or_else(|| error("请先选择更新来源。"))?;
        (pending.start_request(), Channel::resolve(&source)?)
    };
    let data = request
        .run_until_cancelled(channel.fetch(None))
        .await
        .ok_or_else(|| error("更新检查已取消。"))??;
    let release = parse_release(
        &data,
        channel,
        &Version::parse(env!("CARGO_PKG_VERSION")).unwrap(),
    )?;
    let portable_url = release
        .as_ref()
        .map(|r| {
            let v = &r.version;
            let name = if cfg!(target_os = "macos") {
                format!("FileTools_{v}_universal.dmg")
            } else if cfg!(target_os = "linux") {
                if std::env::var_os("APPIMAGE").is_some() {
                    format!("FileTools_{v}_amd64.AppImage")
                } else {
                    format!("FileTools_{v}_amd64.deb")
                }
            } else {
                format!("FileTools-{v}-windows-portable.zip")
            };
            r.channel.asset(v, &name)
        })
        .transpose()?;
    let mut pending = updates.0.lock();
    if request.is_cancelled() {
        return Err(error("更新检查已取消。"));
    }
    let version = release.as_ref().map(|r| r.version.clone());
    pending.release = release;
    Ok(UpdateInfo {
        portable_url,
        version,
        installed: installed(),
    })
}

#[tauri::command]
pub async fn download_app_update(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    updates: State<'_, UpdateState>,
    payload: UpdateRequest,
) -> CommandResult<bool> {
    state
        .service
        .authenticate(window.label(), &payload.session)?;
    if !installed() {
        return Err(error("便携版请手动下载新版本。"));
    }
    if state.service.has_active_tasks()? {
        return Ok(false);
    }
    let (release, request) = {
        let mut pending = updates.0.lock();
        let update = pending
            .release
            .as_ref()
            .filter(|u| u.version == payload.version)
            .ok_or_else(|| error("请重新检查更新。"))?
            .clone();
        if pending.bytes.is_some() {
            return Ok(true);
        }
        (update, pending.start_request())
    };
    let bytes = request
        .run_until_cancelled(release.channel.fetch(Some(&release.version)))
        .await
        .ok_or_else(|| error("本次更新已取消。"))??;
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        verify_installer(&bytes, &release.version, &release.signature)?;
        Ok::<_, CommandError>(bytes)
    })
    .await
    .map_err(|_| error("无法验证更新。"))??;
    let mut pending = updates.0.lock();
    if request.is_cancelled() {
        return Err(error("本次更新已取消。"));
    }
    pending.bytes = Some(bytes.into());
    Ok(true)
}

#[tauri::command]
pub async fn apply_app_update(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    updates: State<'_, UpdateState>,
    payload: UpdateRequest,
) -> CommandResult<()> {
    state
        .service
        .authenticate(window.label(), &payload.session)?;
    if payload.on_exit {
        let mut pending = updates.0.lock();
        if pending.bytes.is_none()
            || pending
                .release
                .as_ref()
                .is_none_or(|u| u.version != payload.version)
        {
            return Err(error("请先下载更新。"));
        }
        let notify = !pending.on_exit;
        pending.on_exit = true;
        drop(pending);
        if notify {
            let _ = state.notifications.notify(
                "FileTools 更新已就绪",
                &format!(
                    "版本 {} 已下载并验证，任务结束后退出即可更新。",
                    payload.version
                ),
            );
        }
        return Ok(());
    }
    updates.install(&state.service, Some(&payload.version))
}

#[tauri::command]
pub async fn discard_app_update(
    window: WebviewWindow,
    state: State<'_, RuntimeState>,
    updates: State<'_, UpdateState>,
    session: SessionEnvelope,
) -> CommandResult<()> {
    state.service.authenticate(window.label(), &session)?;
    updates.0.lock().discard();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_mirror_stays_on_the_configured_https_directory() {
        for invalid in [
            "",
            "http://example.org/",
            "file:///local",
            "https://name@example.org/",
            "https://example.org/?a=1",
            "https://example.org/#feed",
        ] {
            assert!(update_mirror(invalid).is_err());
        }
        for suffix in ["", "/"] {
            let base = update_mirror(&format!("https://example.org/filetools{suffix}")).unwrap();
            assert_eq!(
                mirror_file(&base, "latest.json").unwrap().as_str(),
                "https://example.org/filetools/latest.json"
            );
            assert_eq!(
                mirror_file(&base, "FileTools_0.1.25_x64-setup.exe")
                    .unwrap()
                    .as_str(),
                "https://example.org/filetools/FileTools_0.1.25_x64-setup.exe"
            );
        }
    }

    #[test]
    fn superseding_and_disabling_updates_stop_pending_network_requests() {
        let mut state = Pending::default();
        let first = state.start_request();
        let second = state.start_request();
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
        state.on_exit = true;
        state.discard();
        assert!(second.is_cancelled());
        assert!(!state.on_exit);
        assert!(!state.start_request().is_cancelled());
    }

    #[test]
    fn updates_require_signed_versions_and_exact_release_asset() {
        let current = Version::new(1, 0, 1);
        let mut feed = serde_json::json!({"version":"1.0.2","platforms":{"windows-x86_64":{"url":installer_url("1.0.2"),"signature":"invalid"}}});
        let parse = |f: &serde_json::Value| {
            parse_release(&serde_json::to_vec(f).unwrap(), Channel::Github, &current)
        };
        assert!(parse(&feed).unwrap().is_some());
        assert!(verify_installer(b"MZ", "1.0.2", "invalid").is_err());
        feed["platforms"]["windows-x86_64"]["url"] = installer_url("1.0.3").into();
        assert!(parse(&feed).is_err());
        feed["version"] = "1.0.1".into();
        assert!(parse(&feed).unwrap().is_none());
        feed["version"] = "1.0.0".into();
        assert!(parse(&feed).unwrap().is_none());
        for version in ["", "1.0", "1.00.1", "1.0.1-beta", "1.0.1/other", "1.0.1.2"] {
            assert!(!valid_version(version));
        }
    }

    #[test]
    fn gitlab_requires_a_project_and_limits_http_to_private_ipv4() {
        let private = std::net::Ipv4Addr::new(10, 0, 0, 1);
        assert!(parse_project(&format!("http://{private}:8080/api/v4/projects/42")).is_some());
        for invalid in [
            "http://gitlab.example.org/api/v4/projects/42",
            "http://192.0.2.1/api/v4/projects/42",
            "https://name@gitlab.example.org/api/v4/projects/42",
            "https://gitlab.example.org/api/v4/projects/42?key=invalid",
            "https://gitlab.example.org/api/v4/projects/42#feed",
            "https://gitlab.example.org/api/v4/projects/0",
            "https://gitlab.example.org/api/v4/projects/group/name",
        ] {
            assert!(parse_project(invalid).is_none());
        }
    }

    #[test]
    fn gitlab_redirects_stay_with_the_same_project_and_file() {
        let api = parse_project("https://gitlab.example.org/api/v4/projects/42").unwrap();
        let release = "/releases/v1.0.1/downloads/latest.json";
        let registry = "/packages/generic/release-assets/v1.0.1/latest.json";
        for suffix in [release, registry] {
            let url = Url::parse(&format!("{api}{suffix}")).unwrap();
            assert!(gitlab_redirect(&api, &url, "latest.json"));
            assert!(!gitlab_redirect(&api, &url, "other.json"));
        }
        for invalid in [
            format!("{api}0{registry}"),
            format!("{api}{release}?query"),
            format!("{api}/other/latest.json"),
            format!("{api}/releases/void/downloads/latest.json"),
            format!("https://other.example.org/api/v4/projects/42{registry}"),
            format!("http://gitlab.example.org/api/v4/projects/42{release}"),
        ] {
            assert!(!gitlab_redirect(
                &api,
                &Url::parse(&invalid).unwrap(),
                "latest.json"
            ));
        }
    }

    #[test]
    fn local_source_switch_does_not_store_credentials_or_cross_channels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.json");
        let url = "https://gitlab.example.org/api/v4/projects/42";
        let source = UpdateSource::Gitlab {
            project: url.into(),
        };
        save_source(&path, &source).unwrap();
        assert_eq!(read_source(&path).unwrap(), Some(source.clone()));
        assert_eq!(
            Channel::resolve(&source)
                .unwrap()
                .asset("1.0.2", "a.zip")
                .unwrap(),
            format!("{url}/releases/v1.0.2/downloads/a.zip")
        );
        assert!(save_source(
            &path,
            &UpdateSource::Gitlab {
                project: format!("{url}?token=example")
            }
        )
        .is_err());
        assert_eq!(read_source(&path).unwrap(), Some(source));
        save_source(&path, &UpdateSource::Github).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), r#"{"kind":"github"}"#);
    }

    #[test]
    #[ignore = "requires both releases, local installer, authenticated gh and FILETOOLS_GITLAB_PROJECT_API"]
    fn live_release_channels_match_signed_installer() {
        tauri::async_runtime::block_on(async {
            let v = env!("CARGO_PKG_VERSION");
            let local = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                "../../artifacts/release/FileTools-{v}-windows/{}",
                installer_name(v)
            )))
            .unwrap();
            let gitlab = Channel::resolve(&UpdateSource::Gitlab {
                project: std::env::var("FILETOOLS_GITLAB_PROJECT_API").unwrap(),
            })
            .unwrap();
            let mut previous = None;
            for channel in [Channel::Github, gitlab] {
                let data = channel.fetch(None).await.unwrap();
                if let Some(first) = previous {
                    assert!(data == first);
                }
                let current = Version::parse(v).unwrap();
                assert!(parse_release(&data, channel.clone(), &current)
                    .unwrap()
                    .is_none());
                assert!(parse_release(
                    &data,
                    channel.clone(),
                    &Version::new(current.major + 1, 0, 0)
                )
                .unwrap()
                .is_none());
                let release = parse_release(&data, channel.clone(), &Version::new(0, 0, 0))
                    .unwrap()
                    .unwrap();
                assert_eq!(release.version, v);
                let mut bytes = channel.fetch(Some(v)).await.unwrap();
                assert!(bytes == local);
                verify_installer(&bytes, v, &release.signature).unwrap();
                assert!(verify_installer(&bytes, "0.0.0", &release.signature).is_err());
                bytes[5] ^= 1;
                assert!(verify_installer(&bytes, v, &release.signature).is_err());
                previous = Some(data);
            }
        });
    }
}
