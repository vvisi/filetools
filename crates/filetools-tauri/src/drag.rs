//! Native drag/drop only resolves locations. All transfers go through the
//! same task preflight, review and queue as picker-initiated transfers.
use filetools_core::{domain::MAX_TASK_BATCH_ITEMS, FileToolsError, LocalRoot, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct UploadSource {
    root: PathBuf,
    path: PathBuf,
    name: String,
    directory: bool,
}

pub(crate) fn inspect_sources(paths: Vec<PathBuf>) -> Result<Vec<UploadSource>> {
    if !(1..=MAX_TASK_BATCH_ITEMS).contains(&paths.len()) {
        return Err(FileToolsError::BadRequest(
            "Invalid upload batch size".into(),
        ));
    }
    paths
        .into_iter()
        .map(|path| {
            let parent = path
                .parent()
                .ok_or_else(|| FileToolsError::BadRequest("Select a file or subfolder".into()))?;
            let source = LocalRoot::new(parent)?.resolve_existing(&path)?;
            let name = source
                .path()
                .file_name()
                .and_then(|value| value.to_str())
                .filter(|name| !name.is_empty() && name.trim() == *name)
                .ok_or_else(|| FileToolsError::BadRequest("Unsupported upload name".into()))?;
            let meta = std::fs::symlink_metadata(source.path())?;
            if !(meta.is_dir() || meta.is_file()) {
                return Err(FileToolsError::BadRequest("Unsupported upload type".into()));
            }
            Ok(UploadSource {
                root: source.root().into(),
                path: source.path().into(),
                name: name.to_owned(),
                directory: meta.is_dir(),
            })
        })
        .collect()
}

/// Called immediately on pointer release. The active Shell view under the
/// pointer distinguishes tabs sharing one Explorer top-level window. Never
/// guess a path from window captions, search results or virtual folders.
#[cfg(windows)]
pub(crate) fn download_directory(desktop: Option<&Path>) -> Option<PathBuf> {
    use windows::{
        core::Interface,
        Win32::{
            Foundation::POINT,
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, IServiceProvider,
                    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
                },
                Variant::VARIANT,
            },
            UI::{
                Shell::{
                    IShellBrowser, IShellWindows, IWebBrowser2, SID_STopLevelBrowser, ShellWindows,
                },
                WindowsAndMessaging::{
                    GetAncestor, GetClassNameW, GetCursorPos, IsChild, WindowFromPoint, GA_ROOT,
                },
            },
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: This guard is constructed only on successful COM initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: No window handles are owned or retained. COM references are
    // scoped to this blocking worker and released before its apartment guard.
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point).ok()?;
        let hit = WindowFromPoint(point);
        let root = GetAncestor(hit, GA_ROOT);
        let mut buffer = [0u16; 96];
        let length = GetClassNameW(root, &mut buffer);
        match String::from_utf16_lossy(&buffer[..length as usize]).as_str() {
            "Progman" | "WorkerW" => return desktop.filter(|p| p.is_dir()).map(Path::to_owned),
            "CabinetWClass" | "ExploreWClass" => (),
            _ => return None,
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let _guard = Apartment;
        let windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        for index in 0..windows.Count().ok()? {
            let Ok(tab) = windows.Item(&VARIANT::from(index)) else {
                continue;
            };
            let Ok(browser) = tab.cast::<IWebBrowser2>() else {
                continue;
            };
            if browser.HWND().map(|h| h.0).ok() != Some(root.0 as isize) {
                continue;
            }
            let service = tab.cast::<IServiceProvider>().ok()?;
            let shell: IShellBrowser = service.QueryService(&SID_STopLevelBrowser).ok()?;
            let view = shell.QueryActiveShellView().ok()?.GetWindow().ok()?;
            if hit != view && !IsChild(view, hit).as_bool() {
                continue;
            }
            let url = tauri::Url::parse(&browser.LocationURL().ok()?.to_string()).ok()?;
            let path = url.to_file_path().ok()?;
            return path.is_dir().then_some(path);
        }
    }
    None
}

#[cfg(not(windows))]
pub(crate) fn download_directory(_: Option<&Path>) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_sources_distinguish_extensionless_files_and_dotted_directories() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("说明 书");
        let directory = root.path().join("photos.2026");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&file, b"abc").unwrap();
        let sources = inspect_sources(vec![file.clone(), directory]).unwrap();
        assert_eq!(sources[0].name, "说明 书");
        assert!(!sources[0].directory);
        assert!(sources[1].directory);
        assert_eq!(sources[0].path, file.canonicalize().unwrap());
        assert!(inspect_sources(vec![]).is_err());
        assert!(inspect_sources(vec![file; MAX_TASK_BATCH_ITEMS + 1]).is_err());
        assert!(inspect_sources(vec![root.path().join("missing")]).is_err());
        assert!(inspect_sources(vec![PathBuf::from("relative.txt")]).is_err());
    }
}
