//! Windows Volume Shadow Copy (VSS) integration.
//!
//! No usable open-source Rust crate creates a VSS snapshot today:
//! `vshadow` is AGPL-3.0 and read-only, `sootmark-vss` only parses existing
//! NTFS stores, and `windows` 0.58 exposes the *management* interfaces but
//! not `IVssBackupComponents` — the one you need to actually take a snapshot.
//!
//! So this module binds `vssapi.dll` directly with `extern "system"` and calls
//! the COM vtable by index. That avoids depending on `windows-rs` internal
//! macros and keeps the whole thing auditable in one file.
//!
//! Flow (Microsoft's "Simple Shadow Copy Creation for Backup"):
//!
//! ```text
//! CreateVssBackupComponents → InitializeForBackup → SetContext(VSS_CTX_BACKUP)
//!   → StartSnapshotSet → AddToSnapshotSet("C:\") → PrepareForBackup
//!   → DoSnapshotSet → GetSnapshotProperties → read \\?\GLOBALROOT\Device\...
//!   → BackupComplete
//! ```

#[cfg(windows)]
mod imp {
    use anyhow::{Context, Result};
    use std::path::PathBuf;

    type HRESULT = i32;
    type HResult = HRESULT;

    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub struct Guid {
        pub data1: u32,
        pub data2: u16,
        pub data3: u16,
        pub data4: [u8; 8],
    }
    impl Guid {
        pub const fn zeroed() -> Self {
            Self { data1: 0, data2: 0, data3: 0, data4: [0; 8] }
        }
    }

    // ── VSS constants (vss.h) ──────────────────────────────────────────
    const VSS_CTX_BACKUP: i32 = 0x0000_0002;
    const VSS_BT_FULL: i32 = 0x1;
    const VSS_OBJECT_SNAPSHOT: i32 = 3;
    const S_OK: i32 = 0;

    // ── COM / DLL imports ──────────────────────────────────────────────
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut core::ffi::c_void, coinit: u32) -> HResult;
        fn CoUninitialize();
    }

    // `CreateVssBackupComponents` is exported by vssapi.dll but is NOT in the
    // import library, so static linking fails with LNK2019. Resolve both
    // entry points at runtime instead — this is what other tools do.
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut core::ffi::c_void;
        fn GetProcAddress(module: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
    }

    type CreateVssBackupComponentsFn =
        unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HResult;
    type VssFreeSnapshotPropertiesFn = unsafe extern "system" fn(*mut VssSnapshotProp);

    struct VssApi {
        create: CreateVssBackupComponentsFn,
        free_props: VssFreeSnapshotPropertiesFn,
    }

    fn load_vss_api() -> Result<VssApi> {
        unsafe {
            let name: Vec<u16> = "vssapi.dll\0".encode_utf16().collect();
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                anyhow::bail!("无法加载 vssapi.dll");
            }
            let get = |sym: &[u8]| -> *mut core::ffi::c_void {
                GetProcAddress(module, sym.as_ptr())
            };
            // The exported name carries the Internal suffix; the undecorated
            // symbol in vssapi.dll is a C++ mangled name.
            let create = get(b"CreateVssBackupComponentsInternal\0");
            let free_props = get(b"VssFreeSnapshotProperties\0");
            if create.is_null() || free_props.is_null() {
                anyhow::bail!("vssapi.dll 缺少必需的导出函数");
            }
            Ok(VssApi {
                create: std::mem::transmute(create),
                free_props: std::mem::transmute(free_props),
            })
        }
    }

    const COINIT_MULTITHREADED: u32 = 0;

    // CLSID_VSSCoordinator {e579ab5f-1cc4-44b4-bed9-de0991ff0623}
    const CLSID_VSS_COORDINATOR: Guid = Guid {
        data1: 0xe579_ab5f,
        data2: 0x1cc4,
        data3: 0x44b4,
        data4: [0xbe, 0xd9, 0xde, 0x09, 0x91, 0xff, 0x06, 0x23],
    };
    // IID_IVssBackupComponents {665c1d5f-c218-414d-a05d-7fef5f9d5c86}
    const IID_IVSS_BACKUP_COMPONENTS: Guid = Guid {
        data1: 0x665c_1d5f,
        data2: 0xc218,
        data3: 0x414d,
        data4: [0xa0, 0x5d, 0x7f, 0xef, 0x5f, 0x9d, 0x5c, 0x86],
    };

    #[repr(C)]
    pub struct VssSnapshotProp {
        pub m_snapshot_id: Guid,
        pub m_snapshot_set_id: Guid,
        pub m_lsnapshots_count: i32,
        pub m_pwsz_snapshot_device_object: *mut u16,
        pub m_pwsz_original_volume_name: *mut u16,
        pub m_pwsz_originating_machine: *mut u16,
        pub m_pwsz_service_machine: *mut u16,
        pub m_pwsz_exposed_name: *mut u16,
        pub m_pwsz_exposed_path: *mut u16,
        pub m_provider_id: Guid,
        pub m_lsnapshot_attributes: i32,
        pub m_ts_creation_timestamp: i64,
        pub m_e_status: i32,
    }

    /// Raw `IVssBackupComponents` vtable.
    ///
    /// The slot order is taken verbatim from `vsbackup.h` (Windows SDK
    /// 10.0.26100). COM dispatches by position, so a single wrong slot means
    /// calling a completely different function.
    ///
    /// The comment block here is the **single source of truth** for the slot
    /// numbering. An earlier version of this file carried three different
    /// numbers for `SetContext` (25, 32, 35) in three different places, which
    /// is exactly the kind of drift that makes a vtable crash on the next SDK
    /// bump. The layout below is the one verified end-to-end against a real
    /// shadow copy; the authoritative sequence is:
    ///
    ///   IUnknown:  0 QueryInterface 1 AddRef 2 Release
    ///   IVssBackupComponents:
    ///     3 GetWriterComponentsCount   4 GetWriterComponents
    ///     5 InitializeForBackup        6 SetBackupState
    ///     7 InitializeForRestore       8 SetRestoreState
    ///     9 GatherWriterMetadata      10 GetWriterMetadataCount
    ///    11 GetWriterMetadata         12 FreeWriterMetadata
    ///    13 AddComponent              14 PrepareForBackup
    ///    15 AbortBackup               16 GatherWriterStatus
    ///    17 GetWriterStatusCount      18 FreeWriterStatus
    ///    19 GetWriterStatus           20 SetBackupSucceeded
    ///    21 SetBackupOptions          22 SetSelectedForRestore
    ///    23 SetRestoreOptions         24 SetAdditionalRestores
    ///    25 SetPreviousBackupStamp    26 SaveAsXml
    ///    27 BackupComplete            28 AddAlternativeLocationMapping
    ///    29 AddRestoreSubcomponent    30 SetFileRestoreStatus
    ///    31 AddNewTarget              32 SetRangesFilePath
    ///    33 PreRestore                34 PostRestore
    ///    35 SetContext                36 StartSnapshotSet
    ///    37 AddToSnapshotSet          38 DoSnapshotSet
    ///    39 DeleteSnapshots           40 ImportSnapshots
    ///    41 BreakSnapshotSet          42 GetSnapshotProperties
    #[repr(C)]
    struct Vtbl {
        query_interface: usize, // 0
        add_ref: usize,         // 1
        release: usize,         // 2
        get_writer_components_count: usize, // 3
        get_writer_components: usize,       // 4
        initialize_for_backup: unsafe extern "system" fn(*mut core::ffi::c_void, *const u16) -> HResult, // 5
        set_backup_state: unsafe extern "system" fn(*mut core::ffi::c_void, i32, i32, i32, i32) -> HResult, // 6
        initialize_for_restore: usize,      // 7
        set_restore_state: usize,           // 8
        gather_writer_metadata: unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult, // 9
        get_writer_metadata_count: usize,   // 10
        get_writer_metadata: usize,         // 11
        free_writer_metadata: usize,        // 12
        add_component: usize,               // 13
        prepare_for_backup: unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult, // 14
        abort_backup: usize,                // 15
        gather_writer_status: usize,        // 16
        get_writer_status_count: usize,     // 17
        free_writer_status: usize,          // 18
        get_writer_status: usize,           // 19
        set_backup_succeeded: usize,        // 20
        set_backup_options: usize,          // 21
        set_selected_for_restore: usize,    // 22
        set_restore_options: usize,         // 23
        set_additional_restores: usize,     // 24
        set_previous_backup_stamp: usize,   // 25
        save_as_xml: usize,                 // 26
        backup_complete: unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult, // 27
        add_alternative_location_mapping: usize, // 28
        add_restore_subcomponent: usize,    // 29
        set_file_restore_status: usize,     // 30
        add_new_target: usize,              // 31
        set_ranges_file_path: usize,        // 32
        pre_restore: usize,                 // 33
        post_restore: usize,                // 34
        set_context: unsafe extern "system" fn(*mut core::ffi::c_void, i32) -> HResult, // 35
        start_snapshot_set: unsafe extern "system" fn(*mut core::ffi::c_void, *mut Guid) -> HResult, // 36
        add_to_snapshot_set: unsafe extern "system" fn(*mut core::ffi::c_void, *const u16, Guid, *mut Guid) -> HResult, // 37
        do_snapshot_set: unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult, // 38
        delete_snapshots: unsafe extern "system" fn(*mut core::ffi::c_void, *const Guid, i32, i32, *mut i32, *mut *mut Guid) -> HResult, // 39
        import_snapshots: usize,            // 40
        break_snapshot_set: usize,          // 41
        get_snapshot_properties: unsafe extern "system" fn(*mut core::ffi::c_void, *const Guid, *mut VssSnapshotProp) -> HResult, // 42
        query: usize,                       // 43
        is_volume_supported: usize,         // 44
        disable_writer_classes: usize,      // 45
        enable_writer_classes: usize,       // 46
        disable_writer_instances: usize,    // 47
        expose_snapshot: usize,             // 48
        revert_to_snapshot: usize,          // 49
        query_revert_status: usize,         // 50
    }

    /// `IVssAsync::Wait` lives at vtable slot 4 (QI, AddRef, Release, Cancel, Wait).
    #[repr(C)]
    struct AsyncVtbl {
        query_interface: usize,
        add_ref: usize,
        release: usize,
        cancel: usize,
        wait: unsafe extern "system" fn(*mut core::ffi::c_void, u32) -> HResult,
    }

    pub struct ShadowCopy {
        device: PathBuf,
        /// volume the shadow was taken of, e.g. "D:\"
        volume: String,
        backup: *mut core::ffi::c_void,
        snapshot_id: Guid,
        should_uninit: bool,
    }

    // The COM object is only touched from the thread that created it.
    unsafe impl Send for ShadowCopy {}

    impl ShadowCopy {
        /// A handle for a shadow owned by another process (the helper).
        ///
        /// Nothing is deleted on drop: the helper owns the lifetime, and
        /// deleting a shadow from here would pull it out from under the
        /// helper's next request.
        pub fn detached(device: PathBuf) -> Self {
            Self {
                device,
                volume: String::new(),
                backup: std::ptr::null_mut(),
                snapshot_id: Guid::zeroed(),
                should_uninit: false,
            }
        }

        #[allow(dead_code)]
        pub fn device_path(&self) -> &PathBuf {
            &self.device
        }

        /// Volume this shadow covers ("D:\").
        pub fn volume(&self) -> &str {
            &self.volume
        }

        /// Map an original path into the shadow.
        ///
        /// The shadow device path is volume-relative, so the drive prefix has
        /// to be stripped for **any** letter. Hard-coding `C:\` silently
        /// mapped every D:/E: path to a non-existent location, which made the
        /// caller fall back to direct reads without saying so.
        pub fn map_path(&self, original: &str) -> PathBuf {
            let rel = crate::cas::strip_volume(original).trim_start_matches(['\\', '/']);
            self.device.join(rel)
        }
    }

    impl Drop for ShadowCopy {
        fn drop(&mut self) {
            // a detached handle owns nothing; nothing to release
            if self.backup.is_null() {
                return;
            }
            unsafe {
                let vt = &**(self.backup as *const *const Vtbl);
                let mut deleted = 0i32;
                let mut non_deleted: *mut Guid = std::ptr::null_mut();
                let _ = (vt.delete_snapshots)(
                    self.backup,
                    &self.snapshot_id,
                    1,
                    VSS_OBJECT_SNAPSHOT,
                    &mut deleted,
                    &mut non_deleted,
                );
                let mut async_op: *mut core::ffi::c_void = std::ptr::null_mut();
                let _ = (vt.backup_complete)(self.backup, &mut async_op);
                if !async_op.is_null() {
                    let _ = wait_async(async_op, 30_000);
                }
                // Release()
                let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
                    std::mem::transmute((*(self.backup as *const *const usize)).add(2).read());
                release(self.backup);
                if self.should_uninit {
                    CoUninitialize();
                }
            }
        }
    }

    unsafe fn wait_async(raw: *mut core::ffi::c_void, ms: u32) -> Result<()> {
        let vt = &**(raw as *const *const AsyncVtbl);
        let hr = (vt.wait)(raw, ms);
        // release the async object
        let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
            std::mem::transmute((*(raw as *const *const usize)).add(2).read());
        release(raw);
        if hr == S_OK {
            Ok(())
        } else {
            anyhow::bail!("VSS 异步操作失败 (0x{:08X})", hr as u32)
        }
    }

    pub fn create_shadow_copy(volume: &str) -> Result<ShadowCopy> {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED);
            let should_uninit = hr >= 0;

            let mut backup: *mut core::ffi::c_void = std::ptr::null_mut();
            let api = load_vss_api()?;
            let hr = (api.create)(&mut backup);
            if hr < 0 || backup.is_null() {
                anyhow::bail!(
                    "CreateVssBackupComponents 失败 (0x{:08X})，通常需要管理员权限",
                    hr as u32
                );
            }

            let vt = &**(backup as *const *const Vtbl);

            let hr = (vt.initialize_for_backup)(backup, std::ptr::null());
            if hr < 0 {
                anyhow::bail!("InitializeForBackup 失败 (0x{:08X})，需要管理员权限", hr as u32);
            }

            let hr = (vt.set_context)(backup, VSS_CTX_BACKUP);
            if hr < 0 {
                anyhow::bail!("SetContext 失败 (0x{:08X})", hr as u32);
            }

            let hr = (vt.set_backup_state)(backup, 0, 0, VSS_BT_FULL, 0);
            if hr < 0 {
                anyhow::bail!("SetBackupState 失败 (0x{:08X})", hr as u32);
            }

            let mut async_raw: *mut core::ffi::c_void = std::ptr::null_mut();
            let hr = (vt.gather_writer_metadata)(backup, &mut async_raw);
            if hr < 0 {
                anyhow::bail!("GatherWriterMetadata 失败 (0x{:08X})", hr as u32);
            }
            if !async_raw.is_null() {
                wait_async(async_raw, 120_000).context("等待 writer 元数据")?;
            }

            let mut set_id = Guid::zeroed();
            let hr = (vt.start_snapshot_set)(backup, &mut set_id);
            if hr < 0 {
                anyhow::bail!("StartSnapshotSet 失败 (0x{:08X})", hr as u32);
            }

            let vol: Vec<u16> = volume.encode_utf16().chain(std::iter::once(0)).collect();
            let mut snap_id = Guid::zeroed();
            let hr = (vt.add_to_snapshot_set)(backup, vol.as_ptr(), Guid::zeroed(), &mut snap_id);
            if hr < 0 {
                anyhow::bail!("AddToSnapshotSet 失败 (0x{:08X})", hr as u32);
            }

            let mut async_raw: *mut core::ffi::c_void = std::ptr::null_mut();
            let hr = (vt.prepare_for_backup)(backup, &mut async_raw);
            if hr < 0 {
                anyhow::bail!("PrepareForBackup 失败 (0x{:08X})", hr as u32);
            }
            if !async_raw.is_null() {
                wait_async(async_raw, 120_000).context("等待 PrepareForBackup")?;
            }

            let mut async_raw: *mut core::ffi::c_void = std::ptr::null_mut();
            let hr = (vt.do_snapshot_set)(backup, &mut async_raw);
            if hr < 0 {
                anyhow::bail!("DoSnapshotSet 失败 (0x{:08X})", hr as u32);
            }
            if !async_raw.is_null() {
                wait_async(async_raw, 600_000).context("等待 DoSnapshotSet")?;
            }

            let mut props = std::mem::zeroed::<VssSnapshotProp>();
            let hr = (vt.get_snapshot_properties)(backup, &snap_id, &mut props);
            if hr < 0 {
                anyhow::bail!("GetSnapshotProperties 失败 (0x{:08X})", hr as u32);
            }

            let device_str = if props.m_pwsz_snapshot_device_object.is_null() {
                String::new()
            } else {
                let mut len = 0usize;
                let p = props.m_pwsz_snapshot_device_object;
                while *p.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
            };
            (api.free_props)(&mut props);

            if device_str.is_empty() {
                anyhow::bail!("卷影设备路径为空");
            }

            Ok(ShadowCopy {
                device: PathBuf::from(device_str),
                volume: volume.to_string(),
                backup,
                snapshot_id: snap_id,
                should_uninit,
            })
        }
    }

    pub fn is_elevated() -> bool {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elevation as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elevation.TokenIsElevated != 0
        }
    }

    // Kept for documentation: these identify the coordinator and interface
    // if you ever switch to CoCreateInstance instead of the vssapi factory.
    #[allow(dead_code)]
    const _VSS_IDS: (Guid, Guid) = (CLSID_VSS_COORDINATOR, IID_IVSS_BACKUP_COMPONENTS);
}

#[cfg(not(windows))]
mod imp {
    use anyhow::{bail, Result};
    use std::path::PathBuf;

    pub struct ShadowCopy {
        device: PathBuf,
        volume: String,
    }
    impl ShadowCopy {
        /// A handle for a shadow owned by another process (the helper).
        ///
        /// Nothing is deleted on drop: the helper owns the lifetime, and
        /// deleting a shadow from here would pull it out from under the
        /// helper's next request.
        pub fn detached(device: PathBuf) -> Self {
            Self {
                device,
                volume: String::new(),
                backup: std::ptr::null_mut(),
                snapshot_id: Guid::zeroed(),
                should_uninit: false,
            }
        }

        #[allow(dead_code)]
        pub fn device_path(&self) -> &PathBuf {
            &self.device
        }
        pub fn volume(&self) -> &str {
            &self.volume
        }
        pub fn map_path(&self, original: &str) -> PathBuf {
            PathBuf::from(original)
        }
    }
    pub fn create_shadow_copy(_volume: &str) -> Result<ShadowCopy> {
        bail!("VSS 仅支持 Windows")
    }
    pub fn is_elevated() -> bool {
        false
    }
}

pub use imp::{create_shadow_copy, is_elevated};
#[allow(unused_imports)]
pub use imp::ShadowCopy;
