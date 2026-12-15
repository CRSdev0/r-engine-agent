//! Where a plan's arrays live: in blocks of its own, or read in place from its converted file
//! (`<bundle>.plan`) mapped into memory (Windows), so the pages are the file's: shared by every run of
//! the same build that reads the bundle and handed back by the system under pressure, not the run's own
//! (a profiled scene's bundle plans were 60-90 MB of each run's memory, a mesh effects scene's
//! ~365 MB). A mapped file is never written in place, and a [`Mapping`] keeps its file open as long as its view:
//! when a rename puts another file over one that only a view holds, Windows gives its pages up, and those the view
//! has not read yet read as zeros from then on (two builds that shared a bundle's plan file took an import into an
//! endless loop so). With the file open, what replaces or deletes it leaves the view its bytes.

use std::sync::Arc;

/// A plain array element: `#[repr(C)]`, made only of 4-byte numbers (or bytes), without padding, valid
/// for any bits, so its bytes are its little-endian file encoding.
///
/// # Safety
/// The type is `#[repr(C)]`, has no padding and no invalid bit patterns, and its alignment is at most 4.
pub(crate) unsafe trait Pod: Copy + 'static {}

unsafe impl Pod for u8 {}
unsafe impl Pod for u32 {}
unsafe impl Pod for f32 {}

/// A file, or a range of one, mapped read-only.
pub(crate) struct Mapping {
    base: *const u8,
    len: usize,
    /// The view the bytes lie in (a range starts where the system lets a view start, at or before its first byte)
    view: *const u8,
    #[cfg_attr(windows, allow(dead_code))]
    view_len: usize,
    /// The file, open until the view is gone (the module's doc)
    #[cfg(windows)]
    _file: std::fs::File,
}

/// What a view's offset in its file is a multiple of (Windows' allocation granularity; a multiple of any page size)
#[cfg(any(windows, all(unix, target_pointer_width = "64")))]
const VIEW_ALIGN: u64 = 64 * 1024;

#[cfg(windows)]
mod sys {
    pub(super) type Handle = *mut std::ffi::c_void;
    unsafe extern "system" {
        pub(super) fn CreateFileMappingW(file: Handle, attributes: *const std::ffi::c_void, protect: u32, high: u32, low: u32, name: *const u16) -> Handle;
        pub(super) fn MapViewOfFile(mapping: Handle, access: u32, high: u32, low: u32, bytes: usize) -> *mut std::ffi::c_void;
        pub(super) fn UnmapViewOfFile(base: *const std::ffi::c_void) -> i32;
        pub(super) fn CloseHandle(handle: Handle) -> i32;
    }
    pub(super) const PAGE_READONLY: u32 = 0x02;
    pub(super) const FILE_MAP_READ: u32 = 0x04;
    pub(super) const FILE_SHARE_READ: u32 = 0x01;
    pub(super) const FILE_SHARE_DELETE: u32 = 0x04;
}

#[cfg(all(unix, target_pointer_width = "64"))]
mod sys {
    use std::ffi::{c_int, c_void};
    unsafe extern "C" {
        pub(super) fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
        pub(super) fn munmap(addr: *mut c_void, len: usize) -> c_int;
    }
    pub(super) const PROT_READ: c_int = 1;
    pub(super) const MAP_SHARED: c_int = 1;
}

// (read-only memory: any thread may read it)
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    /// `path` mapped read-only, or None (empty files, other systems, any failure).
    #[cfg(all(windows, target_endian = "little"))]
    pub(crate) fn open(path: &std::path::Path) -> Option<Arc<Mapping>> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use sys::*;
        // (others may read, replace and delete it, and none may write in it)
        let file = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if len == 0 {
            return None;
        }
        unsafe {
            let mapping = CreateFileMappingW(file.as_raw_handle() as Handle, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
            if mapping.is_null() {
                return None;
            }
            // (the view keeps the mapping)
            let base = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            CloseHandle(mapping);
            if base.is_null() {
                return None;
            }
            Some(Arc::new(Mapping { base: base as *const u8, len, view: base as *const u8, view_len: len, _file: file }))
        }
    }

    #[cfg(not(all(windows, target_endian = "little")))]
    pub(crate) fn open(_path: &std::path::Path) -> Option<Arc<Mapping>> {
        None
    }

    /// The `len` bytes of `file` from `offset`, mapped read-only, or None (nothing to map, a range that is not all in
    /// the file, a system without mappings here, any failure). The module store reads its payload files so: a file
    /// that is only ever appended to, whose later bytes are another range's.
    #[cfg(windows)]
    pub(crate) fn range(file: &std::fs::File, offset: u64, len: usize) -> Option<Arc<Mapping>> {
        use std::os::windows::io::AsRawHandle;
        use sys::*;
        if len == 0 {
            return None;
        }
        let end = offset.checked_add(len as u64)?;
        let from = offset - offset % VIEW_ALIGN;
        let skip = (offset - from) as usize;
        let kept = file.try_clone().ok()?;
        unsafe {
            // (a mapping of exactly the file's first `end` bytes: it fails when the file is shorter)
            let mapping = CreateFileMappingW(file.as_raw_handle() as Handle, std::ptr::null(), PAGE_READONLY, (end >> 32) as u32, end as u32, std::ptr::null());
            if mapping.is_null() {
                return None;
            }
            // (the view keeps the mapping)
            let view = MapViewOfFile(mapping, FILE_MAP_READ, (from >> 32) as u32, from as u32, skip + len);
            CloseHandle(mapping);
            if view.is_null() {
                return None;
            }
            Some(Arc::new(Mapping { base: (view as *const u8).add(skip), len, view: view as *const u8, view_len: skip + len, _file: kept }))
        }
    }

    #[cfg(all(unix, target_pointer_width = "64"))]
    pub(crate) fn range(file: &std::fs::File, offset: u64, len: usize) -> Option<Arc<Mapping>> {
        use std::os::fd::AsRawFd;
        use sys::*;
        if len == 0 || offset.checked_add(len as u64)? > file.metadata().ok()?.len() {
            return None;
        }
        let from = offset - offset % VIEW_ALIGN;
        let skip = (offset - from) as usize;
        unsafe {
            let view = mmap(std::ptr::null_mut(), skip + len, PROT_READ, MAP_SHARED, file.as_raw_fd(), from as i64);
            if view as isize == -1 {
                return None;
            }
            Some(Arc::new(Mapping { base: (view as *const u8).add(skip), len, view: view as *const u8, view_len: skip + len }))
        }
    }

    #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
    pub(crate) fn range(_file: &std::fs::File, _offset: u64, _len: usize) -> Option<Arc<Mapping>> {
        None
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            sys::UnmapViewOfFile(self.view as *const std::ffi::c_void);
        }
        #[cfg(all(unix, target_pointer_width = "64"))]
        unsafe {
            sys::munmap(self.view as *mut std::ffi::c_void, self.view_len);
        }
        #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
        let _ = (self.view, self.view_len);
    }
}

/// One of a plan's arrays: its own block, or a range of its mapped file.
pub(crate) enum Array<T: Pod> {
    Owned(Box<[T]>),
    Mapped { file: Arc<Mapping>, offset: usize, len: usize },
}

impl<T: Pod> Array<T> {
    /// `len` items at byte `offset` of `bytes` (in range, `offset` a multiple of 4): a range of `file`
    /// when `bytes` lies inside `file` and is aligned for `T`, else copied.
    pub(crate) fn read(bytes: &[u8], file: Option<&Arc<Mapping>>, offset: usize, len: usize) -> Array<T> {
        let size = len * std::mem::size_of::<T>();
        debug_assert!(offset + size <= bytes.len() && offset % std::mem::align_of::<T>() == 0);
        if let Some(file) = file {
            let file_base = file.base as usize;
            let slice_base = bytes.as_ptr() as usize;
            let file_end = file_base + file.len;
            if slice_base >= file_base
                && slice_base + bytes.len() <= file_end
                && let Some(mapped_offset) = (slice_base - file_base).checked_add(offset)
                && mapped_offset.checked_add(size).is_some_and(|end| end <= file.len)
                && (file_base + mapped_offset).is_multiple_of(std::mem::align_of::<T>())
            {
                return Array::Mapped { file: file.clone(), offset: mapped_offset, len };
            }
        }
        let mut items: Vec<T> = Vec::with_capacity(len);
        unsafe {
            std::ptr::copy_nonoverlapping(bytes[offset..offset + size].as_ptr(), items.as_mut_ptr() as *mut u8, size);
            items.set_len(len);
        }
        Array::Owned(items.into_boxed_slice())
    }

    /// The array in a block of its exact size made now (a mapped one stays mapped).
    pub(crate) fn compacted(&self) -> Array<T> {
        match self {
            Array::Owned(items) => {
                let mut fresh = Vec::with_capacity(items.len());
                fresh.extend_from_slice(items);
                Array::Owned(fresh.into_boxed_slice())
            }
            Array::Mapped { file, offset, len } => Array::Mapped { file: file.clone(), offset: *offset, len: *len },
        }
    }

    /// The items' bytes: their little-endian encoding (see [`Pod`]).
    pub(crate) fn bytes(&self) -> &[u8] {
        let items: &[T] = self;
        unsafe { std::slice::from_raw_parts(items.as_ptr() as *const u8, std::mem::size_of_val(items)) }
    }
}

impl<T: Pod> std::ops::Deref for Array<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Array::Owned(items) => items,
            Array::Mapped { file, offset, len } => unsafe { std::slice::from_raw_parts(file.base.add(*offset) as *const T, *len) },
        }
    }
}

impl<T: Pod> Clone for Array<T> {
    fn clone(&self) -> Self {
        match self {
            Array::Owned(items) => Array::Owned(items.clone()),
            Array::Mapped { file, offset, len } => Array::Mapped { file: file.clone(), offset: *offset, len: *len },
        }
    }
}

impl<T: Pod> Default for Array<T> {
    fn default() -> Self {
        Array::Owned(Box::new([]))
    }
}

impl<T: Pod> From<Vec<T>> for Array<T> {
    fn from(items: Vec<T>) -> Self {
        Array::Owned(items.into_boxed_slice())
    }
}

impl<T: Pod + std::fmt::Debug> std::fmt::Debug for Array<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    const LEN: usize = 1 << 20;

    /// `path` with `LEN` bytes of `fill`, none of them in memory (an unbuffered handle drops the file's cached pages)
    fn written(path: &Path, fill: u8) {
        use std::io::Write;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(&vec![fill; LEN]).unwrap();
        file.sync_all().unwrap();
        drop(file);
        drop(std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path).unwrap());
    }

    /// What a view reads for the first time after its file was replaced by a rename, or deleted, is the file it was made of.
    #[test]
    fn a_view_keeps_its_bytes_when_its_file_is_replaced_or_deleted() {
        let folder = std::env::temp_dir().join(format!("r-engine-mapping-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("mapped");
        let opened: fn(&Path) -> Arc<Mapping> = |path| Mapping::open(path).unwrap();
        let ranged: fn(&Path) -> Arc<Mapping> = |path| Mapping::range(&std::fs::File::open(path).unwrap(), 0, LEN).unwrap();
        for map in [opened, ranged] {
            written(&file, 1);
            let view = map(&file);
            crate::files::write_atomic(&file, &vec![2; LEN]).unwrap();
            assert!(view.bytes().iter().all(|&byte| byte == 1), "replaced");
            assert_eq!(std::fs::read(&file).unwrap()[0], 2, "the new file is in its place");
            drop(view);

            written(&file, 3);
            let view = map(&file);
            std::fs::remove_file(&file).unwrap();
            assert!(view.bytes().iter().all(|&byte| byte == 3), "deleted");
            assert!(!file.exists());
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
