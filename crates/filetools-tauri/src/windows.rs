use filetools_core::{FileToolsError, ProcessTreeControl, Result, SecretProtector};
#[cfg(any(windows, unix))]
use std::thread;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalPathSelectionMode {
    Directory,
    File,
    Source,
}

impl LocalPathSelectionMode {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "directory" => Ok(Self::Directory),
            "file" => Ok(Self::File),
            "source" => Ok(Self::Source),
            _ => Err(FileToolsError::BadRequest(format!(
                "unsupported local path selection mode: {value}"
            ))),
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DpapiProtector;

#[derive(Debug, Default)]
pub struct JobObjectControl {
    #[cfg(windows)]
    jobs: parking_lot::Mutex<std::collections::HashMap<u32, OwnedHandle>>,
    #[cfg(unix)]
    process_groups: parking_lot::Mutex<std::collections::HashSet<u32>>,
}

#[cfg(windows)]
use std::{
    collections::hash_map::Entry, ffi::c_void, io, mem::size_of, os::windows::ffi::OsStrExt, ptr,
};

#[cfg(windows)]
use winsafe::{self as w, co, prelude::*};

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, HANDLE},
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
    },
};

/// Resolve the containing mount, including mounted volumes and UNC shares.
pub fn volume_root(directory: &Path) -> Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
        let directory = std::fs::canonicalize(directory)?;
        let input: Vec<_> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buffer = vec![0u16; 32_768];
        if unsafe { GetVolumePathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) }
            == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let len = buffer
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(buffer.len());
        Ok(std::ffi::OsString::from_wide(&buffer[..len]).into())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;

        let directory = std::fs::canonicalize(directory)?;
        let device = std::fs::metadata(&directory)?.dev();
        let mut current = directory.as_path();
        while let Some(parent) = current.parent() {
            if std::fs::metadata(parent)?.dev() != device {
                break;
            }
            current = parent;
        }
        Ok(current.to_owned())
    }
}

pub fn available_space_bytes(path: &Path) -> Result<Option<u64>> {
    #[cfg(windows)]
    {
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let mut available = 0_u64;
        let succeeded = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if succeeded == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Some(available))
    }
    #[cfg(not(windows))]
    {
        use std::{ffi::CString, io, os::unix::ffi::OsStrExt};

        let path = std::fs::canonicalize(path)?;
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|error| {
            FileToolsError::BadRequest(format!("path contains a null byte: {error}"))
        })?;
        let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(path.as_ptr(), space.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let space = unsafe { space.assume_init() };
        #[cfg(target_os = "macos")]
        let available = u64::from(space.f_bavail);
        #[cfg(not(target_os = "macos"))]
        let available = space.f_bavail;
        Ok(Some(available.saturating_mul(space.f_frsize)))
    }
}

#[cfg(windows)]
const PROCESS_JOB_ACCESS: u32 = PROCESS_SET_QUOTA | PROCESS_TERMINATE;

#[cfg(windows)]
#[derive(Debug)]
struct OwnedHandle(usize);

#[cfg(windows)]
impl OwnedHandle {
    fn new(handle: HANDLE, action: &'static str) -> Result<Self> {
        if handle.is_null() {
            Err(internal_windows_error(action))
        } else {
            Ok(Self(handle as usize))
        }
    }

    fn as_raw(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

#[cfg(windows)]
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.as_raw());
        }
    }
}

#[cfg(windows)]
struct LocalBuffer {
    data: *mut u8,
    len: usize,
}

impl DpapiProtector {
    pub const fn new() -> Self {
        Self
    }
}

impl JobObjectControl {
    pub fn new() -> Result<Self> {
        #[cfg(any(windows, unix))]
        {
            Ok(Self::default())
        }
        #[cfg(not(any(windows, unix)))]
        {
            Err(unsupported_job_object())
        }
    }
}

pub fn select_local_path(
    owner_window: usize,
    mode: LocalPathSelectionMode,
) -> Result<Option<String>> {
    select_local_path_impl(owner_window, mode)
}

#[cfg(windows)]
fn select_local_path_impl(
    owner_window: usize,
    mode: LocalPathSelectionMode,
) -> Result<Option<String>> {
    if mode == LocalPathSelectionMode::Source {
        return select_source_path(owner_window);
    }
    let _com = w::CoInitializeEx(co::COINIT::APARTMENTTHREADED | co::COINIT::DISABLE_OLE1DDE)
        .map_err(|error| native_dialog_error("initialize COM", error))?;
    let dialog = w::CoCreateInstance::<w::IFileOpenDialog>(
        &co::CLSID::FileOpenDialog,
        None,
        co::CLSCTX::INPROC_SERVER,
    )
    .map_err(|error| native_dialog_error("create file dialog", error))?;
    let mut options = dialog
        .GetOptions()
        .map_err(|error| native_dialog_error("read file dialog options", error))?
        | co::FOS::FORCEFILESYSTEM
        | co::FOS::PATHMUSTEXIST;
    match mode {
        LocalPathSelectionMode::Directory => options |= co::FOS::PICKFOLDERS,
        LocalPathSelectionMode::File => options |= co::FOS::FILEMUSTEXIST,
        LocalPathSelectionMode::Source => unreachable!("source mode uses the customized dialog"),
    }
    dialog
        .SetOptions(options)
        .map_err(|error| native_dialog_error("configure file dialog", error))?;

    let owner = unsafe { w::HWND::from_ptr(owner_window as *mut c_void) };
    if !dialog
        .Show(&owner)
        .map_err(|error| native_dialog_error("show file dialog", error))?
    {
        return Ok(None);
    }

    dialog
        .GetResult()
        .and_then(|item| item.GetDisplayName(co::SIGDN::FILESYSPATH))
        .map(Some)
        .map_err(|error| native_dialog_error("read selected path", error))
}

#[cfg(windows)]
const SELECT_CURRENT_FOLDER_CONTROL_ID: u32 = 0x4654_0001;

#[cfg(windows)]
#[windows::core::implement(
    windows::Win32::UI::Shell::IFileDialogEvents,
    windows::Win32::UI::Shell::IFileDialogControlEvents
)]
struct SourceDialogEvents {
    dialog: windows::Win32::UI::Shell::IFileOpenDialog,
    selected_folder: std::sync::Arc<parking_lot::Mutex<Option<String>>>,
}

#[cfg(windows)]
#[allow(non_snake_case)]
impl windows::Win32::UI::Shell::IFileDialogEvents_Impl for SourceDialogEvents_Impl {
    fn OnFileOk(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnFolderChanging(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
        _folder: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnFolderChange(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSelectionChange(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnShareViolation(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
        _item: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<windows::Win32::UI::Shell::FDE_SHAREVIOLATION_RESPONSE> {
        Ok(windows::Win32::UI::Shell::FDESVR_DEFAULT)
    }

    fn OnTypeChange(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnOverwrite(
        &self,
        _dialog: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialog>,
        _item: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<windows::Win32::UI::Shell::FDE_OVERWRITE_RESPONSE> {
        Ok(windows::Win32::UI::Shell::FDEOR_DEFAULT)
    }
}

#[cfg(windows)]
#[allow(non_snake_case)]
impl windows::Win32::UI::Shell::IFileDialogControlEvents_Impl for SourceDialogEvents_Impl {
    fn OnItemSelected(
        &self,
        _customize: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialogCustomize>,
        _control_id: u32,
        _item_id: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnButtonClicked(
        &self,
        _customize: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialogCustomize>,
        control_id: u32,
    ) -> windows::core::Result<()> {
        if control_id != SELECT_CURRENT_FOLDER_CONTROL_ID {
            return Ok(());
        }
        let path = unsafe {
            let value = self
                .dialog
                .GetFolder()?
                .GetDisplayName(windows::Win32::UI::Shell::SIGDN_FILESYSPATH)?;
            let path = value.to_string()?;
            windows::Win32::System::Com::CoTaskMemFree(Some(value.0.cast()));
            path
        };
        *self.selected_folder.lock() = Some(path);
        unsafe { self.dialog.Close(windows::core::HRESULT(0)) }
    }

    fn OnCheckButtonToggled(
        &self,
        _customize: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialogCustomize>,
        _control_id: u32,
        _checked: windows::core::BOOL,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnControlActivating(
        &self,
        _customize: windows::core::Ref<'_, windows::Win32::UI::Shell::IFileDialogCustomize>,
        _control_id: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
fn select_source_path(owner_window: usize) -> Result<Option<String>> {
    use windows::{
        core::{Interface, HSTRING},
        Win32::{
            Foundation::HWND,
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            },
            UI::Shell::{
                FileOpenDialog, IFileDialogCustomize, IFileDialogEvents, IFileOpenDialog,
                FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
        },
    };

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|error| native_windows_dialog_error("initialize source dialog COM", error))?;
    }
    let _com = ComGuard;
    let dialog: IFileOpenDialog = unsafe {
        CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| native_windows_dialog_error("create source dialog", error))?
    };
    unsafe {
        let options = dialog
            .GetOptions()
            .map_err(|error| native_windows_dialog_error("read source dialog options", error))?;
        dialog
            .SetOptions(options | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST)
            .map_err(|error| native_windows_dialog_error("configure source dialog", error))?;
    }
    let customize: IFileDialogCustomize = dialog
        .cast()
        .map_err(|error| native_windows_dialog_error("customize source dialog", error))?;
    unsafe {
        customize
            .AddPushButton(
                SELECT_CURRENT_FOLDER_CONTROL_ID,
                &HSTRING::from("选择当前文件夹"),
            )
            .map_err(|error| native_windows_dialog_error("add source folder button", error))?;
    }
    let selected_folder = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let events: IFileDialogEvents = SourceDialogEvents {
        dialog: dialog.clone(),
        selected_folder: std::sync::Arc::clone(&selected_folder),
    }
    .into();
    let cookie = unsafe { dialog.Advise(&events) }
        .map_err(|error| native_windows_dialog_error("subscribe source dialog", error))?;
    let show_result = unsafe { dialog.Show(Some(HWND(owner_window as *mut c_void))) };
    let _ = unsafe { dialog.Unadvise(cookie) };
    if let Some(path) = selected_folder.lock().take() {
        return Ok(Some(path));
    }
    match show_result {
        Ok(()) => unsafe {
            let value = dialog
                .GetResult()
                .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
                .map_err(|error| native_windows_dialog_error("read selected source", error))?;
            let path = value.to_string().map_err(|error| {
                FileToolsError::Internal(format!("decode selected source failed: {error}"))
            })?;
            windows::Win32::System::Com::CoTaskMemFree(Some(value.0.cast()));
            Ok(Some(path))
        },
        Err(error) if error.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() => {
            Ok(None)
        }
        Err(error) => Err(native_windows_dialog_error("show source dialog", error)),
    }
}

#[cfg(windows)]
fn native_windows_dialog_error(
    action: &'static str,
    error: windows::core::Error,
) -> FileToolsError {
    FileToolsError::Internal(format!("{action} failed: {error}"))
}

#[cfg(windows)]
fn native_dialog_error(action: &'static str, error: co::HRESULT) -> FileToolsError {
    FileToolsError::Internal(format!("{action} failed: {error}"))
}

#[cfg(not(windows))]
fn select_local_path_impl(
    _owner_window: usize,
    mode: LocalPathSelectionMode,
) -> Result<Option<String>> {
    let dialog = rfd::FileDialog::new();
    let selected = match mode {
        LocalPathSelectionMode::Directory | LocalPathSelectionMode::Source => dialog.pick_folder(),
        LocalPathSelectionMode::File => dialog.pick_file(),
    };
    Ok(selected.map(|path| path.to_string_lossy().into_owned()))
}

#[cfg(windows)]
impl LocalBuffer {
    fn from_blob(blob: CRYPT_INTEGER_BLOB, action: &'static str) -> Result<Self> {
        if blob.cbData > 0 && blob.pbData.is_null() {
            return Err(FileToolsError::SecretUnavailable(format!(
                "{action} returned an invalid buffer"
            )));
        }
        Ok(Self {
            data: blob.pbData,
            len: blob.cbData as usize,
        })
    }

    fn to_vec(&self) -> Vec<u8> {
        if self.len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(self.data, self.len).to_vec() }
        }
    }
}

#[cfg(windows)]
impl Drop for LocalBuffer {
    fn drop(&mut self) {
        if !self.data.is_null() {
            unsafe {
                LocalFree(self.data.cast::<c_void>());
            }
        }
    }
}

impl SecretProtector for DpapiProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        protect(plaintext)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        unprotect(ciphertext)
    }
}

impl ProcessTreeControl for JobObjectControl {
    fn attach_kill_on_close(&self, process_id: u32) -> Result<()> {
        attach_kill_on_close(self, process_id)
    }

    fn terminate_and_wait(&self, process_id: u32, timeout: Duration) -> Result<()> {
        terminate_and_wait(self, process_id, timeout)
    }

    fn detach(&self, process_id: u32) {
        detach_process(self, process_id);
    }

    fn wait_after_terminate(&self, process_id: u32, timeout: Duration) -> Result<()> {
        wait_after_terminate(self, process_id, timeout)
    }
}

#[cfg(windows)]
fn protect(plaintext: &[u8]) -> Result<Vec<u8>> {
    let input = input_blob(plaintext)?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let succeeded = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if succeeded == 0 {
        return Err(secret_windows_error("protect secret"));
    }
    LocalBuffer::from_blob(output, "protect secret").map(|buffer| buffer.to_vec())
}

#[cfg(windows)]
fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>> {
    let input = input_blob(ciphertext)?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let succeeded = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if succeeded == 0 {
        return Err(secret_windows_error("unprotect secret"));
    }
    LocalBuffer::from_blob(output, "unprotect secret").map(|buffer| buffer.to_vec())
}

#[cfg(windows)]
fn input_blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        FileToolsError::SecretUnavailable("secret payload exceeds the DPAPI size limit".into())
    })?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

#[cfg(windows)]
fn attach_kill_on_close(control: &JobObjectControl, process_id: u32) -> Result<()> {
    if process_id == 0 {
        return Err(FileToolsError::BadRequest(
            "process id must be greater than zero".into(),
        ));
    }

    let mut jobs = control.jobs.lock();
    jobs.retain(|_, job| match job_active_processes(job) {
        Ok(0) => false,
        Ok(_) | Err(_) => true,
    });
    match jobs.entry(process_id) {
        Entry::Occupied(_) => Ok(()),
        Entry::Vacant(entry) => {
            let job = create_kill_on_close_job()?;
            assign_process(&job, process_id)?;
            entry.insert(job);
            Ok(())
        }
    }
}

#[cfg(windows)]
fn terminate_and_wait(
    control: &JobObjectControl,
    process_id: u32,
    timeout: Duration,
) -> Result<()> {
    let job = control.jobs.lock().remove(&process_id).ok_or_else(|| {
        FileToolsError::Internal(format!(
            "process {process_id} is not attached to a FileTools job object"
        ))
    })?;
    if unsafe { TerminateJobObject(job.as_raw(), 1) } == 0 {
        return Err(internal_windows_error("terminate process job"));
    }
    wait_for_job_exit(&job, process_id, timeout)
}

#[cfg(windows)]
fn create_kill_on_close_job() -> Result<OwnedHandle> {
    let job = OwnedHandle::new(
        unsafe { CreateJobObjectW(ptr::null(), ptr::null()) },
        "create process job",
    )?;
    let mut information = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let configured = unsafe {
        SetInformationJobObject(
            job.as_raw(),
            JobObjectExtendedLimitInformation,
            (&information as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if configured == 0 {
        return Err(internal_windows_error("configure process job"));
    }
    Ok(job)
}

#[cfg(windows)]
fn assign_process(job: &OwnedHandle, process_id: u32) -> Result<()> {
    let process = OwnedHandle::new(
        unsafe { OpenProcess(PROCESS_JOB_ACCESS, 0, process_id) },
        "open process for job assignment",
    )?;
    if unsafe { AssignProcessToJobObject(job.as_raw(), process.as_raw()) } != 0 {
        return Ok(());
    }

    let error_code = unsafe { GetLastError() };
    let message = if error_code == ERROR_ACCESS_DENIED {
        "assign process to job failed because the process is already in an incompatible job or access was denied"
            .to_string()
    } else {
        format!(
            "assign process to job failed: {}",
            io::Error::from_raw_os_error(error_code as i32)
        )
    };
    Err(FileToolsError::Internal(message))
}

#[cfg(windows)]
fn wait_for_job_exit(job: &OwnedHandle, process_id: u32, timeout: Duration) -> Result<()> {
    let started = Instant::now();
    loop {
        if job_active_processes(job)? == 0 {
            return Ok(());
        }

        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Err(FileToolsError::Timeout(format!(
                "process tree {process_id} did not terminate within {timeout:?}"
            )));
        }
        thread::sleep(Duration::from_millis(10).min(timeout.saturating_sub(elapsed)));
    }
}

#[cfg(windows)]
fn job_active_processes(job: &OwnedHandle) -> Result<u32> {
    let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    let queried = unsafe {
        QueryInformationJobObject(
            job.as_raw(),
            JobObjectBasicAccountingInformation,
            (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast::<c_void>(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    };
    if queried == 0 {
        Err(internal_windows_error("query process job state"))
    } else {
        Ok(accounting.ActiveProcesses)
    }
}

#[cfg(windows)]
fn secret_windows_error(action: &'static str) -> FileToolsError {
    FileToolsError::SecretUnavailable(format!("{action} failed: {}", io::Error::last_os_error()))
}

#[cfg(windows)]
fn internal_windows_error(action: &'static str) -> FileToolsError {
    FileToolsError::Internal(format!("{action} failed: {}", io::Error::last_os_error()))
}

#[cfg(not(windows))]
fn protect(_plaintext: &[u8]) -> Result<Vec<u8>> {
    Err(FileToolsError::SecretUnavailable(
        "Windows current-user DPAPI is unavailable on this platform".into(),
    ))
}

#[cfg(not(windows))]
fn unprotect(_ciphertext: &[u8]) -> Result<Vec<u8>> {
    Err(FileToolsError::SecretUnavailable(
        "Windows current-user DPAPI is unavailable on this platform".into(),
    ))
}

#[cfg(unix)]
fn attach_kill_on_close(control: &JobObjectControl, process_id: u32) -> Result<()> {
    let group = process_group_id(process_id)?;
    if unsafe { libc::getpgid(group) } != group {
        return Err(FileToolsError::BadRequest(
            "Expected a dedicated child process group".into(),
        ));
    }
    control.process_groups.lock().insert(process_id);
    Ok(())
}

#[cfg(unix)]
fn terminate_and_wait(
    control: &JobObjectControl,
    process_id: u32,
    _timeout: Duration,
) -> Result<()> {
    let process_group = process_group_id(process_id)?;
    if !control.process_groups.lock().contains(&process_id) {
        return Err(FileToolsError::BadRequest(
            "Process group is not registered".into(),
        ));
    }
    let terminated = unsafe { libc::kill(-process_group, libc::SIGKILL) };
    if terminated == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error.into());
        }
    }

    Ok(())
}

#[cfg(unix)]
fn wait_after_terminate(
    control: &JobObjectControl,
    process_id: u32,
    timeout: Duration,
) -> Result<()> {
    let process_group = process_group_id(process_id)?;
    let started = Instant::now();
    loop {
        if unsafe { libc::kill(-process_group, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            control.process_groups.lock().remove(&process_id);
            return Ok(());
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Err(FileToolsError::Timeout(format!(
                "process group {process_id} did not terminate within {timeout:?}"
            )));
        }
        thread::sleep(Duration::from_millis(10).min(timeout.saturating_sub(elapsed)));
    }
}

#[cfg(unix)]
fn process_group_id(process_id: u32) -> Result<i32> {
    let process_group = i32::try_from(process_id).map_err(|_| {
        FileToolsError::BadRequest("process id is outside the supported range".into())
    })?;
    if process_group <= 1 {
        Err(FileToolsError::BadRequest(
            "process id must be greater than zero".into(),
        ))
    } else {
        Ok(process_group)
    }
}

#[cfg(windows)]
fn detach_process(control: &JobObjectControl, process_id: u32) {
    let mut jobs = control.jobs.lock();
    if jobs
        .get(&process_id)
        .is_some_and(|job| matches!(job_active_processes(job), Ok(0)))
    {
        jobs.remove(&process_id);
    }
}

#[cfg(windows)]
fn wait_after_terminate(
    _control: &JobObjectControl,
    _process_id: u32,
    _timeout: Duration,
) -> Result<()> {
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn wait_after_terminate(
    _control: &JobObjectControl,
    _process_id: u32,
    _timeout: Duration,
) -> Result<()> {
    Err(unsupported_job_object())
}

#[cfg(unix)]
fn detach_process(control: &JobObjectControl, process_id: u32) {
    control.process_groups.lock().remove(&process_id);
}

#[cfg(not(any(windows, unix)))]
fn detach_process(_control: &JobObjectControl, _process_id: u32) {}

#[cfg(unix)]
impl Drop for JobObjectControl {
    fn drop(&mut self) {
        for process_id in self.process_groups.get_mut().drain() {
            if let Ok(process_group) = process_group_id(process_id) {
                unsafe {
                    libc::kill(-process_group, libc::SIGKILL);
                }
            }
        }
    }
}

#[cfg(not(any(windows, unix)))]
fn attach_kill_on_close(_control: &JobObjectControl, _process_id: u32) -> Result<()> {
    Err(unsupported_job_object())
}

#[cfg(not(any(windows, unix)))]
fn terminate_and_wait(
    _control: &JobObjectControl,
    _process_id: u32,
    _timeout: Duration,
) -> Result<()> {
    Err(unsupported_job_object())
}

#[cfg(not(any(windows, unix)))]
fn unsupported_job_object() -> FileToolsError {
    FileToolsError::Internal("process-tree controls are unavailable on this platform".into())
}

#[cfg(test)]
mod tests {
    use super::LocalPathSelectionMode;
    use filetools_core::ErrorCode;

    #[test]
    fn local_path_selection_modes_are_stable() {
        assert_eq!(
            LocalPathSelectionMode::parse("directory").unwrap(),
            LocalPathSelectionMode::Directory
        );
        assert_eq!(
            LocalPathSelectionMode::parse("file").unwrap(),
            LocalPathSelectionMode::File
        );
        assert_eq!(
            LocalPathSelectionMode::parse("source").unwrap(),
            LocalPathSelectionMode::Source
        );
        assert_eq!(
            LocalPathSelectionMode::parse("anything-else")
                .unwrap_err()
                .code(),
            ErrorCode::FtBadRequest
        );
    }
}
