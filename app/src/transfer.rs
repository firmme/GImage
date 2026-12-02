use std::path::PathBuf;

#[derive(Default, Debug)]
pub struct FileOperationResult {
    pub count: usize,
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub error: Option<String>,
}

#[cfg(windows)]
mod win {
    use std::mem::size_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::{cell::RefCell, rc::Rc};
    use windows::Win32::{
        Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, GlobalFree, HWND,
            POINT, S_OK,
        },
        Graphics::Gdi::ScreenToClient,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject,
                STGMEDIUM, TYMED_HGLOBAL,
            },
            DataExchange::RegisterClipboardFormatW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::{
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
                IDropSource, IDropSource_Impl, OleFlushClipboard, OleGetClipboard, OleInitialize,
                OleSetClipboard, OleUninitialize, ReleaseStgMedium,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::{
            Shell::*,
            WindowsAndMessaging::{
                GA_ROOT, GetAncestor, GetCursorPos, IDC_SIZEALL, LoadCursorW, SetCursor,
                WindowFromPoint,
            },
        },
    };
    use super::FileOperationResult;
    use windows::core::{BOOL, HRESULT, PCWSTR, Ref, Result, implement, w};

    pub struct OleApartment;

    impl OleApartment {
        pub fn new() -> Result<Self> {
            unsafe {
                OleInitialize(None)?;
            }
            Ok(Self)
        }
    }

    impl Drop for OleApartment {
        fn drop(&mut self) {
            unsafe { OleUninitialize() };
        }
    }

    pub fn hwnd(window: &crate::MainWindow) -> Option<HWND> {
        use slint::ComponentHandle;
        window_hwnd(window.window())
    }

    pub fn window_hwnd(window: &slint::Window) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use slint::winit_030::WinitWindowAccessor;
        window.with_winit_window(|window| {
                let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
                    return None;
                };
                Some(HWND(handle.hwnd.get() as _))
            })
            .flatten()
    }

    pub fn cursor_in_client(hwnd: HWND, scale: f32) -> Option<(f32, f32)> {
        let mut point = POINT::default();
        unsafe {
            GetCursorPos(&mut point).ok()?;
            if GetAncestor(WindowFromPoint(point), GA_ROOT) != hwnd {
                return None;
            }
            ScreenToClient(hwnd, &mut point).ok().ok()?;
        }
        Some((point.x as f32 / scale, point.y as f32 / scale))
    }

    pub fn wide_path(path: &Path) -> Vec<u16> {
        std::ffi::OsStr::new(&crate::util::display_path(path))
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    fn data_object(paths: &[PathBuf]) -> Result<IDataObject> {
        let pidls: Vec<_> = paths
            .iter()
            .map(|path| unsafe { ILCreateFromPathW(PCWSTR(wide_path(path).as_ptr())).cast_const() })
            .collect();
        let array = if pidls.iter().any(|pidl| pidl.is_null()) {
            Err(windows::core::Error::from_thread())
        } else {
            unsafe { SHCreateShellItemArrayFromIDLists(&pidls) }
        };
        for pidl in pidls {
            if !pidl.is_null() {
                unsafe { ILFree(Some(pidl.cast_mut())) };
            }
        }
        unsafe { array?.BindToHandler(None, &BHID_DataObject) }
    }

    #[implement(IDropSource)]
    struct FileDrag {
        hwnd: HWND,
        target: Box<dyn Fn() -> slint::SharedString>,
        destination: Rc<RefCell<slint::SharedString>>,
    }

    impl IDropSource_Impl for FileDrag_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() {
                return DRAGDROP_S_CANCEL;
            }
            if keys.contains(MK_LBUTTON) {
                return S_OK;
            }
            let path = (self.target)();
            if path.is_empty() {
                return if cursor_in_client(self.hwnd, 1.0).is_some() {
                    DRAGDROP_S_CANCEL
                } else {
                    DRAGDROP_S_DROP
                };
            }
            *self.destination.borrow_mut() = path;
            DRAGDROP_S_CANCEL
        }

        fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
            if !(self.target)().is_empty()
                && let Ok(cursor) = unsafe { LoadCursorW(None, IDC_SIZEALL) }
            {
                unsafe {
                    SetCursor(Some(cursor));
                }
                return S_OK;
            }
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    pub fn drag(
        hwnd: HWND,
        paths: &[PathBuf],
        target: impl Fn() -> slint::SharedString + 'static,
    ) -> Result<slint::SharedString> {
        let _ole = OleApartment::new()?;
        let data = data_object(paths)?;
        let destination = Rc::new(RefCell::new(slint::SharedString::default()));
        let source: IDropSource = FileDrag {
            hwnd,
            target: Box::new(target),
            destination: Rc::clone(&destination),
        }
        .into();
        unsafe {
            SHDoDragDrop(
                Some(hwnd),
                &data,
                &source,
                DROPEFFECT_COPY | DROPEFFECT_LINK,
            )?;
        }
        Ok(std::mem::take(&mut *destination.borrow_mut()))
    }

    fn format(id: u16) -> FORMATETC {
        FORMATETC {
            cfFormat: id,
            dwAspect: DVASPECT_CONTENT.0 as u32,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        }
    }

    pub fn put_clipboard(paths: &[PathBuf], cut: bool) -> std::result::Result<(), String> {
        (|| -> Result<()> {
            let _ole = OleApartment::new()?;
            let data = data_object(paths)?;
            unsafe {
                let drop_effect =
                    format(RegisterClipboardFormatW(w!("Preferred DropEffect")) as u16);
                let memory = GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>())?;
                let value = GlobalLock(memory).cast::<u32>();
                if value.is_null() {
                    let _ = GlobalFree(Some(memory));
                    return Err(windows::core::Error::from_thread());
                }
                *value = if cut {
                    DROPEFFECT_MOVE.0
                } else {
                    DROPEFFECT_COPY.0
                };
                let _ = GlobalUnlock(memory);
                let mut medium = STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    ..Default::default()
                };
                medium.u.hGlobal = memory;
                if let Err(error) = data.SetData(&drop_effect, &medium, true) {
                    ReleaseStgMedium(&mut medium);
                    return Err(error);
                }
                OleSetClipboard(&data)?;
                OleFlushClipboard()
            }
        })()
        .map_err(|error| format!("无法写入文件剪贴板：{error}"))
    }

    pub fn get_clipboard() -> std::result::Result<(Vec<PathBuf>, bool), String> {
        (|| -> Result<_> {
            let _ole = OleApartment::new()?;
            unsafe {
                let data = OleGetClipboard()?;
                let mut files = data.GetData(&format(CF_HDROP.0))?;
                let drop = HDROP(files.u.hGlobal.0);
                let count = DragQueryFileW(drop, u32::MAX, None);
                let paths = (0..count)
                    .filter_map(|index| {
                        let length = DragQueryFileW(drop, index, None) as usize;
                        let mut name = vec![0; length + 1];
                        let read = DragQueryFileW(drop, index, Some(&mut name)) as usize;
                        (read != 0)
                            .then(|| PathBuf::from(std::ffi::OsString::from_wide(&name[..read])))
                    })
                    .collect();
                ReleaseStgMedium(&mut files);
                let mut cutting = false;
                let effect = format(RegisterClipboardFormatW(w!("Preferred DropEffect")) as u16);
                if let Ok(mut medium) = data.GetData(&effect) {
                    let memory = medium.u.hGlobal;
                    if windows::Win32::System::Memory::GlobalSize(memory) >= size_of::<u32>() {
                        let value = GlobalLock(memory).cast::<u32>();
                        if !value.is_null() {
                            cutting = *value & DROPEFFECT_MOVE.0 != 0;
                            let _ = GlobalUnlock(memory);
                        }
                    }
                    ReleaseStgMedium(&mut medium);
                }
                Ok((paths, cutting))
            }
        })()
        .map_err(|_| "剪贴板中没有可粘贴的文件。".into())
    }

    fn shell_item(path: &Path) -> Result<IShellItem> {
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path(path).as_ptr()), None) }
    }

    #[implement(IFileOperationProgressSink)]
    struct MoveResult {
        source: PathBuf,
        moves: Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
    }

    impl IFileOperationProgressSink_Impl for MoveResult_Impl {
        fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, status: HRESULT, created: Ref<IShellItem>) -> Result<()> {
            if status.is_ok() && let Some(item) = created.as_ref() {
                let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }?;
                let path = unsafe { PathBuf::from(std::ffi::OsString::from_wide(name.as_wide())) };
                unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(name.0.cast())); }
                let path = path.canonicalize().unwrap_or(path);
                self.moves.borrow_mut().push((self.source.clone(), path));
            }
            Ok(())
        }

        fn StartOperations(&self) -> Result<()> { Ok(()) }
        fn FinishOperations(&self, _: HRESULT) -> Result<()> { Ok(()) }
        fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
        fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
        fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
        fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
        fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
        fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
        fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
        fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
        fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> { Ok(()) }
        fn ResetTimer(&self) -> Result<()> { Ok(()) }
        fn PauseTimer(&self) -> Result<()> { Ok(()) }
        fn ResumeTimer(&self) -> Result<()> { Ok(()) }
    }

    pub fn file_operation(
        paths: Vec<PathBuf>,
        target: Option<PathBuf>,
        moving: bool,
    ) -> FileOperationResult {
        let moves = Rc::new(RefCell::new(Vec::new()));
        let run = || -> anyhow::Result<usize> {
            let _ole = OleApartment::new()?;
            let destination = target
                .as_ref()
                .map(|path| path.canonicalize())
                .transpose()?;
            let folder = destination.as_deref().map(shell_item).transpose()?;
            let operation: IFileOperation =
                unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)? };
            let flags = if folder.is_some() {
                FOF_RENAMEONCOLLISION | FOF_NOCONFIRMATION | FOFX_EARLYFAILURE
            } else {
                FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE
            };
            let mut count = 0;
            let mut seen = std::collections::HashSet::new();
            unsafe {
                operation.SetOperationFlags(flags)?;
                for path in paths {
                    let path = std::path::absolute(path)?;
                    let metadata = path.symlink_metadata()?;
                    if !seen.insert(path.clone()) {
                        continue;
                    }
                    if let Some(destination) = &destination {
                        if metadata.is_dir() {
                            let canonical = path.canonicalize()?;
                            anyhow::ensure!(
                                !destination.starts_with(&canonical),
                                "不能将目录放入自身或其子目录。"
                            );
                        }
                        if moving
                            && path
                                .parent()
                                .and_then(|parent| parent.canonicalize().ok())
                                .as_ref()
                                == Some(destination)
                        {
                            continue;
                        }
                    }
                    let item = shell_item(&path)?;
                    if let Some(folder) = &folder {
                        if moving {
                            let sink: IFileOperationProgressSink = MoveResult {
                                source: path.canonicalize().unwrap_or(path.clone()),
                                moves: Rc::clone(&moves),
                            }.into();
                            operation.MoveItem(&item, folder, PCWSTR::null(), &sink)?;
                        } else {
                            operation.CopyItem(&item, folder, PCWSTR::null(), None)?;
                        }
                    } else {
                        operation.DeleteItem(&item, None)?;
                    }
                    count += 1;
                }
                if count > 0 {
                    operation.PerformOperations()?;
                    anyhow::ensure!(
                        !operation.GetAnyOperationsAborted()?.as_bool(),
                        "文件操作未全部完成。"
                    );
                }
            }
            Ok(count)
        };
        let result = run();
        let moves = std::mem::take(&mut *moves.borrow_mut());
        match result {
            Ok(count) => FileOperationResult { count, moves, error: None },
            Err(error) => FileOperationResult {
                count: moves.len(),
                moves,
                error: Some(format!("文件操作未全部完成：{error}")),
            },
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn shell_drag_data_can_offer_files_from_multiple_directories() {
            let _ole = OleApartment::new().unwrap();
            let directory = tempfile::tempdir().unwrap();
            let first = directory.path().join("asset.png");
            let nested = directory.path().join("nested");
            std::fs::create_dir(&nested).unwrap();
            let second = nested.join("视频.mp4");
            std::fs::write(&first, b"image").unwrap();
            std::fs::write(&second, b"video").unwrap();
            let data = data_object(&[first, second]).unwrap();
            unsafe {
                let mut medium = data.GetData(&format(CF_HDROP.0)).unwrap();
                let count = DragQueryFileW(HDROP(medium.u.hGlobal.0), u32::MAX, None);
                ReleaseStgMedium(&mut medium);
                assert_eq!(count, 2);
            }
        }

        #[test]
        fn shell_copy_and_move_preserve_existing_files() {
            let directory = tempfile::tempdir().unwrap();
            let original = directory.path().join("asset.png");
            let destination = directory.path().join("target");
            std::fs::create_dir(&destination).unwrap();
            let existing = destination.join("asset.png");
            std::fs::write(&original, b"new").unwrap();
            std::fs::write(&existing, b"old").unwrap();
            let copy = file_operation(vec![original.clone()], Some(destination.clone()), false);
            assert_eq!(copy.count, 1, "{copy:?}");
            assert!(copy.error.is_none(), "{copy:?}");
            assert_eq!(std::fs::read(&existing).unwrap(), b"old");
            assert!(original.is_file());
            let moved = file_operation(vec![original.clone()], Some(destination.clone()), true);
            assert_eq!(moved.count, 1, "{moved:?}");
            assert!(moved.error.is_none(), "{moved:?}");
            assert_eq!(moved.moves.len(), 1);
            assert_eq!(std::fs::read(&moved.moves[0].1).unwrap(), b"new");
            assert_eq!(std::fs::read(existing).unwrap(), b"old");
            assert!(!original.exists());
            assert_eq!(std::fs::read_dir(destination).unwrap().count(), 3);
        }
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
pub fn put_clipboard(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    if cut {
        return Err("此平台暂不支持文件剪切。".into());
    }
    arboard::Clipboard::new()
        .and_then(|mut board| board.set().file_list(paths))
        .map_err(|error| error.to_string())
}

#[cfg(not(windows))]
pub fn get_clipboard() -> Result<(Vec<PathBuf>, bool), String> {
    arboard::Clipboard::new()
        .and_then(|mut board| board.get().file_list())
        .map(|paths| (paths, false))
        .map_err(|error| error.to_string())
}

#[cfg(not(windows))]
pub fn file_operation(_: Vec<PathBuf>, _: Option<PathBuf>, _: bool) -> FileOperationResult {
    FileOperationResult { error: Some("此平台暂不支持文件操作。".into()), ..Default::default() }
}
