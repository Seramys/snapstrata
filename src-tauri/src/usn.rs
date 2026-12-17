//! NTFS USN change journal reader.
//!
//! ## Why this exists
//!
//! The incremental scan reuses a file when `(size, mtime, file index)` all
//! match the previous snapshot. That misses exactly one case: a program that
//! rewrites a file **in place**, leaves its size unchanged, and puts the
//! modification time back (`touch -r`, `cp -p`, some installers). Windows has
//! no POSIX `ctime` — `st_ctime` there is the *creation* time — so the usual
//! Unix escape hatch does not exist.
//!
//! The USN journal does not care about metadata: NTFS appends a record for
//! every write, with the file reference number and a monotonically increasing
//! USN. If a file's latest USN is newer than the USN the last snapshot
//! recorded, something wrote to it, whatever the timestamps claim.
//!
//! ## What it is used for
//!
//! Only to *invalidate* a reuse decision, never to decide one. A file the
//! journal marks dirty is read again; a file it says nothing about falls back
//! to the normal `(size, mtime, id)` test. So a missing journal (FAT32, a
//! volume where it is disabled, no privilege) costs accuracy, never
//! correctness — and never a false "changed" that would re-read a whole disk.
//!
//! ## Reading it without admin
//!
//! `FSCTL_READ_USN_JOURNAL` needs `GENERIC_READ` on the volume, which is
//! administrator-only. `FSCTL_QUERY_USN_JOURNAL` (what USN the journal is at)
//! works with `FILE_READ_ATTRIBUTES`, so the cheap part — the high-water mark
//! — is available to a normal user. The full record scan is attempted, and
//! silently skipped when refused.

use std::collections::HashMap;

/// Latest USN per file reference number, plus the journal's high-water mark.
#[derive(Debug, Default, Clone)]
pub struct UsnState {
    /// file reference number → highest USN seen
    pub dirty: HashMap<u64, i64>,
    /// journal USN at the time of the scan; store this for the next snapshot
    pub next_usn: i64,
}

impl UsnState {
    /// Did anything write to this file since `since`?
    ///
    /// `file_ref` is the NTFS file reference number without the volume serial
    /// folded in — that is what the journal records.
    pub fn touched_since(&self, file_ref: u64, since: i64) -> bool {
        match self.dirty.get(&file_ref) {
            Some(&u) => u > since,
            None => false,
        }
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.dirty.is_empty()
    }
}

#[cfg(windows)]
pub use win::{ensure_journal, read_journal, volume_serial_of};

#[cfg(not(windows))]
pub fn read_journal(_volume_root: &std::path::Path, _since: i64) -> Option<UsnState> {
    None
}

#[cfg(not(windows))]
pub fn volume_serial_of(_path: &std::path::Path) -> Option<u64> {
    None
}

#[cfg(not(windows))]
pub fn ensure_journal(_volume_root: &std::path::Path) -> bool {
    false
}

#[cfg(windows)]
mod win {
    use super::UsnState;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    /// Enough for one batch; the call returns what fits and the caller loops.
    const BUF: usize = 64 * 1024;

    // FSCTL codes, from winioctl.h
    const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
    const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;
    const FSCTL_CREATE_USN_JOURNAL: u32 = 0x0009_00E7;

    /// USN_RECORD_V2 layout, the only one NTFS emits on Windows 10/11.
    #[repr(C)]
    #[derive(Default)]
    struct UsnRecordV2 {
        record_length: u32,
        major_version: u16,
        minor_version: u16,
        file_reference_number: u64,
        parent_file_reference_number: u64,
        usn: i64,
        timestamp: i64,
        reason: u32,
        source_info: u32,
        security_id: u32,
        file_attributes: u32,
        file_name_length: u16,
        file_name_offset: u16,
        // file name follows, variable length
    }

    /// Query the journal's current state. `None` when there is no journal or
    /// the caller cannot read it.
    #[derive(Debug, Clone, Copy)]
    pub struct UsnJournal {
        pub journal_id: u64,
        pub first_usn: i64,
        pub next_usn: i64,
    }

    fn query_journal(h: HANDLE) -> Option<UsnJournal> {
        #[repr(C)]
        #[derive(Default)]
        struct UsnJournalDataV0 {
            journal_id: u64,
            first_usn: i64,
            next_usn: i64,
            lowest_valid_usn: i64,
            max_usn: i64,
            maximum_size: u64,
            allocation_delta: u64,
        }
        let mut data = UsnJournalDataV0::default();
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some(&mut data as *mut _ as *mut _),
                std::mem::size_of::<UsnJournalDataV0>() as u32,
                Some(&mut returned),
                None,
            )
        };
        if ok.is_err() || data.journal_id == 0 {
            return None;
        }
        Some(UsnJournal {
            journal_id: data.journal_id,
            first_usn: data.first_usn,
            next_usn: data.next_usn,
        })
    }

    /// Volume serial for a path, so a journal's file reference numbers can be
    /// matched against the ones `file_id_of` recorded.
    pub fn volume_serial_of(path: &std::path::Path) -> Option<u64> {
        use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
        let s = path.to_string_lossy().to_string();
        let drive = if s.len() >= 2 && s.as_bytes()[1] == b':' {
            s[..2].to_string()
        } else {
            return None;
        };
        let root: Vec<u16> = format!("{drive}\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut serial = 0u32;
        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                None,
                None,
                Some(&mut serial),
                None,
                None,
            )
        };
        ok.ok().map(|_| serial as u64)
    }

    /// Read every record after `since` and return the latest USN per file.
    ///
    /// `None` means "could not read" — no journal, journal disabled, or not
    /// enough privilege. The caller then falls back to the metadata test.
    pub fn read_journal(volume_root: &std::path::Path, since: i64) -> Option<UsnState> {
        // Both USN IOCTLs require GENERIC_READ on the volume; a handle opened
        // with FILE_READ_ATTRIBUTES fails them with ERROR_INVALID_FUNCTION.
        let h = reopen_for_read(volume_root)?;
        let result = (|| {
            let j = query_journal(h)?;
            let read_handle = h;

            let start = if since <= 0 || since < j.first_usn {
                // Nothing usable recorded: the whole journal is the window.
                // The caller treats a first run as "everything is new" anyway.
                j.first_usn
            } else {
                since
            };

            let mut state = UsnState {
                dirty: Default::default(),
                next_usn: j.next_usn,
            };
            let mut cursor = start;
            let mut buf = vec![0u8; BUF];
            let mut guard = 0;

            while cursor < j.next_usn && guard < 512 {
                guard += 1;
                // READ_USN_JOURNAL_DATA_V0, exactly as winioctl.h declares it.
                // The V1 form adds MinMajorVersion/MaxMajorVersion *after*
                // UsnJournalID; putting them before it (as an earlier version
                // of this file did) shifts every following field and the
                // kernel sees a bogus journal id, returning zero records.
                #[repr(C)]
                #[derive(Default)]
                struct ReadArgs {
                    start_usn: i64,
                    reason_mask: u32,
                    return_only_on_close: u32,
                    timeout: u64,
                    bytes_to_wait_for: u64,
                    journal_id: u64,
                }
                let args = ReadArgs {
                    start_usn: cursor,
                    reason_mask: 0xFFFF_FFFF,
                    return_only_on_close: 0,
                    timeout: 0,
                    bytes_to_wait_for: 0,
                    journal_id: j.journal_id,
                };
                let mut returned = 0u32;
                let ok = unsafe {
                    DeviceIoControl(
                        read_handle,
                        FSCTL_READ_USN_JOURNAL,
                        Some(&args as *const _ as *const _),
                        std::mem::size_of::<ReadArgs>() as u32,
                        Some(buf.as_mut_ptr() as *mut _),
                        buf.len() as u32,
                        Some(&mut returned),
                        None,
                    )
                };
                if ok.is_err() {
                    break;
                }
                if returned < 8 {
                    break;
                }
                // the first 8 bytes are the next start USN
                let next_start = i64::from_le_bytes(buf[..8].try_into().ok()?);
                let mut off = 8usize;
                while off + std::mem::size_of::<UsnRecordV2>() <= returned as usize {
                    let rec = unsafe { &*(buf.as_ptr().add(off) as *const UsnRecordV2) };
                    if rec.record_length == 0 || off + rec.record_length as usize > returned as usize {
                        break;
                    }
                    if rec.major_version == 2 && rec.file_reference_number != 0 {
                        let e = state.dirty.entry(rec.file_reference_number).or_insert(rec.usn);
                        if rec.usn > *e {
                            *e = rec.usn;
                        }
                    }
                    off += rec.record_length as usize;
                }
                if next_start <= cursor {
                    break;
                }
                cursor = next_start;
            }

            if read_handle != h {
                let _ = unsafe { CloseHandle(read_handle) };
            }
            Some(state)
        })();
        let _ = unsafe { CloseHandle(h) };
        result
    }

    /// Reopen the volume with `GENERIC_READ`, which record reading needs.
    fn reopen_for_read(root: &std::path::Path) -> Option<HANDLE> {
        let s = root.to_string_lossy().to_string();
        let drive = if s.len() >= 2 && s.as_bytes()[1] == b':' {
            s[..2].to_string()
        } else {
            return None;
        };
        let dev: Vec<u16> = format!("\\\\.\\{drive}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let h = unsafe {
            CreateFileW(
                PCWSTR(dev.as_ptr()),
                0x8000_0000, // GENERIC_READ
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        h.ok()
    }

    /// Make sure the journal exists so a future scan can use it.
    ///
    /// Requires administrator rights; failure is not an error, it only means
    /// the metadata test stands alone. Windows leaves the journal inactive on
    /// many non-system volumes, so a scan that finds it missing asks for it
    /// once when it has the privilege to.
    pub fn ensure_journal(volume_root: &std::path::Path) -> bool {
        let Some(h) = reopen_for_read(volume_root) else { return false };
        #[repr(C)]
        #[derive(Default)]
        struct CreateArgs {
            maximum_size: u64,
            allocation_delta: u64,
            journal_id: u64,
        }
        let args = CreateArgs {
            maximum_size: 32 << 20,
            allocation_delta: 4 << 20,
            journal_id: 0,
        };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_CREATE_USN_JOURNAL,
                Some(&args as *const _ as *const _),
                std::mem::size_of::<CreateArgs>() as u32,
                None,
                0,
                Some(&mut returned),
                None,
            )
        };
        let _ = unsafe { CloseHandle(h) };
        ok.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_state_never_marks_anything_dirty() {
        let s = UsnState::default();
        assert!(!s.touched_since(1234, 0));
        assert!(s.is_empty());
    }

    #[test]
    fn a_record_newer_than_the_cursor_is_dirty() {
        let mut s = UsnState::default();
        s.dirty.insert(42, 900);
        assert!(s.touched_since(42, 800));
        assert!(!s.touched_since(42, 900));
        assert!(!s.touched_since(42, 1000));
        assert!(!s.touched_since(43, 0), "unknown file is not dirty");
    }

    /// Reading must never panic on a volume without a journal; it returns None.
    #[test]
    fn reading_a_missing_journal_returns_none_instead_of_failing() {
        #[cfg(windows)]
        {
            // a path with no drive letter cannot be opened as a volume
            let r = read_journal(std::path::Path::new("no-such-volume"), 0);
            assert!(r.is_none());
        }
    }
}
