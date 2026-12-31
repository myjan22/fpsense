//! Text output through RivaTuner Statistics Server, which draws inside the game and therefore
//! also over exclusive fullscreen. We only write text into the memory RTSS shares for this.
//!
//! The layout follows RTSSSharedMemory.h, format 2.x. Everything in it comes from another program,
//! so offsets are checked against the real size of the mapping before use.

use crate::ipc;
use crate::util::wide;
use std::sync::atomic::{AtomicU32, Ordering::*};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Memory::*;

const SIGNATURE: u32 = u32::from_be_bytes(*b"RTSS");
const TEXT: usize = 256;
const OWNER: usize = 256;
const LONG_TEXT: usize = 4096;
// Header fields, as indices of u32.
const VERSION: usize = 1;
const ENTRY_SIZE: usize = 5;
const ENTRIES_OFFSET: usize = 6;
const ENTRY_COUNT: usize = 7;
const FRAME: usize = 8;
const BUSY: usize = 9;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Error {
    NotRunning,
    /// Another program is writing; try again shortly.
    Busy,
    /// Unknown format, or all text slots are taken.
    Unusable,
}

/// Shows `text`, or gives the slot back with `None`.
pub fn show(text: Option<&str>) -> Result<(), Error> {
    unsafe {
        let map = OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide("RTSSSharedMemoryV2").as_ptr());
        if map.is_null() {
            return Err(if GetLastError() == ERROR_ACCESS_DENIED { Error::Unusable } else { Error::NotRunning });
        }
        // Mapped anew each time: a view kept open would keep the memory alive after RTSS is gone.
        let view = MapViewOfFile(map, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0);
        CloseHandle(map);
        if view.Value.is_null() {
            return Err(Error::Unusable);
        }
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(view.Value, &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
        let r = write(view.Value as *mut u8, info.RegionSize, &format!("FPSense{}", ipc::instance()), text);
        UnmapViewOfFile(view);
        r
    }
}

/// # Safety
/// `mem` must be valid for reads and writes of `len` bytes and aligned for u32.
unsafe fn write(mem: *mut u8, len: usize, owner: &str, text: Option<&str>) -> Result<(), Error> {
    if len < (BUSY + 1) * 4 {
        return Err(Error::Unusable);
    }
    // SAFETY: inside the header, whose size was just checked.
    let field = |i: usize| unsafe { AtomicU32::from_ptr(mem.add(i * 4) as *mut u32) };
    let get = |i: usize| field(i).load(Acquire) as usize;
    if field(0).load(Acquire) != SIGNATURE {
        return Err(Error::NotRunning); // RTSS marks the memory as dead when it closes
    }
    let version = get(VERSION);
    let (size, offset, count) = (get(ENTRY_SIZE), get(ENTRIES_OFFSET), get(ENTRY_COUNT));
    let long = version >= 0x2_0007;
    let used = TEXT + OWNER + if long { LONG_TEXT } else { 0 };
    let end = size.checked_mul(count).and_then(|n| n.checked_add(offset));
    if version >> 16 != 2 || size < used || end.is_none_or(|e| e > len) {
        return Err(Error::Unusable);
    }
    // SAFETY: entries lie within `len`, checked above.
    let at = |entry: usize, pos: usize| unsafe { mem.add(offset + entry * size + pos) };
    let read = |entry: usize| -> Vec<u8> { (0..OWNER).map(|i| unsafe { at(entry, TEXT + i).read_volatile() }).take_while(|b| *b != 0).collect() };
    let put = |entry: usize, pos: usize, room: usize, s: &[u8]| {
        for i in 0..room {
            let b = if i + 1 < room { s.get(i).copied().unwrap_or(0) } else { 0 };
            unsafe { at(entry, pos + i).write_volatile(b) };
        }
    };

    let locks = version >= 0x2_000E;
    if locks && field(BUSY).fetch_or(1, AcqRel) & 1 != 0 {
        return Err(Error::Busy);
    }
    // Slot 0 belongs to RTSS itself.
    let mine = (1..count).find(|e| read(*e) == owner.as_bytes());
    let result = match (text, mine) {
        (None, None) => Ok(()),
        (None, Some(e)) => {
            put(e, 0, used, &[]);
            Ok(())
        }
        (Some(text), _) => match mine.or_else(|| (1..count).find(|e| read(*e).is_empty())) {
            None => Err(Error::Unusable),
            Some(e) => {
                put(e, TEXT, OWNER, owner.as_bytes());
                let (pos, room) = if long { (TEXT + OWNER, LONG_TEXT) } else { (0, TEXT) };
                put(e, pos, room, text.as_bytes());
                Ok(())
            }
        },
    };
    field(FRAME).fetch_add(1, AcqRel); // makes RTSS redraw
    if locks {
        field(BUSY).fetch_and(!1, AcqRel);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: usize = 64;

    fn memory(version: u32, size: usize, count: usize) -> Vec<u32> {
        let mut m = vec![0u32; (HEAD + size * count) / 4];
        m[0] = SIGNATURE;
        m[VERSION] = version;
        (m[ENTRY_SIZE], m[ENTRIES_OFFSET], m[ENTRY_COUNT]) = (size as u32, HEAD as u32, count as u32);
        m
    }

    fn put(m: &mut [u32], owner: &str, text: Option<&str>) -> Result<(), Error> {
        unsafe { write(m.as_mut_ptr() as *mut u8, m.len() * 4, owner, text) }
    }

    fn string(m: &[u32], pos: usize) -> String {
        let bytes: Vec<u8> = m.iter().flat_map(|v| v.to_le_bytes()).skip(HEAD + pos).take_while(|b| *b != 0).collect();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn uses_and_returns_its_own_slot() {
        let size = TEXT + OWNER + LONG_TEXT;
        let mut m = memory(0x2_0014, size, 4);
        put(&mut m, "Other", Some("theirs")).unwrap();
        put(&mut m, "Me", Some("a much longer text")).unwrap();
        put(&mut m, "Me", Some("mine")).unwrap();
        assert_eq!((string(&m, size + TEXT), string(&m, size + 512)), ("Other".into(), "theirs".into()));
        assert_eq!((string(&m, 2 * size + TEXT), string(&m, 2 * size + 512)), ("Me".into(), "mine".into()));
        assert_eq!((string(&m, TEXT), string(&m, 3 * size + TEXT)), ("".into(), "".into()));
        assert_eq!((m[FRAME], m[BUSY]), (3, 0));
        put(&mut m, "Me", None).unwrap();
        assert_eq!((string(&m, 2 * size + TEXT), string(&m, 2 * size + 512)), ("".into(), "".into()));
        assert_eq!(string(&m, size + 512), "theirs");
    }

    #[test]
    fn old_format_has_short_text() {
        let mut m = memory(0x2_0000, 512, 2);
        put(&mut m, "Me", Some(&"x".repeat(400))).unwrap();
        assert_eq!(string(&m, 512).len(), 255);
        assert_eq!(put(&mut m, "You", Some("x")), Err(Error::Unusable), "all slots taken");
    }

    #[test]
    fn rejects_bad_memory() {
        let good = memory(0x2_0014, 4608, 2);
        let with = |i: usize, v: u32| {
            let mut m = good.clone();
            m[i] = v;
            let before = m.clone();
            let r = put(&mut m, "Me", Some("x"));
            assert_eq!(m, before);
            r
        };
        assert_eq!(with(0, 0xDEAD), Err(Error::NotRunning));
        assert_eq!(with(VERSION, 0x3_0000), Err(Error::Unusable));
        assert_eq!(with(ENTRY_SIZE, 100), Err(Error::Unusable));
        assert_eq!(with(ENTRY_COUNT, 3), Err(Error::Unusable));
        assert_eq!(with(ENTRIES_OFFSET, u32::MAX), Err(Error::Unusable));
        assert_eq!(with(BUSY, 1), Err(Error::Busy));
        assert_eq!(put(&mut [0; 4], "Me", None), Err(Error::Unusable));
    }
}
