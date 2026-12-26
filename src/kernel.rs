// SPDX-License-Identifier: GPL-3.0-only

//! What the keyboard asks of the kernel: speed while a finger waits, and memory only while it is used.
//!
//! Between two touches the processor slows down, and a tablet runs the keyboard on its small cores.
//! It then takes ten times as long to find a word as it has to.

/// As long as it exists, this thread and those it starts run on a fast core at full speed
#[derive(Debug)]
pub struct Hurry(());

impl Hurry {
    pub fn new() -> Self {
        ask_for(1024);
        Self(())
    }
}

impl Drop for Hurry {
    fn drop(&mut self) {
        ask_for(0);
    }
}

/// The least part of the fastest core's speed, of 1024, that the kernel plans with
fn ask_for(speed: u32) {
    /// `struct sched_attr` of the kernel
    #[repr(C)]
    #[derive(Default)]
    struct Attributes {
        size: u32,
        policy: u32,
        flags: u64,
        nice: i32,
        priority: u32,
        times: [u64; 3],
        least: u32,
        most: u32,
    }
    let flags = libc::SCHED_FLAG_KEEP_ALL | libc::SCHED_FLAG_UTIL_CLAMP_MIN;
    let attributes = Attributes {
        size: size_of::<Attributes>() as u32,
        flags: flags as u64,
        least: speed,
        ..Attributes::default()
    };
    // SAFETY: the kernel only reads the structure, whose size it is told. A kernel that cannot do
    // this refuses, and the work is slower then.
    unsafe {
        libc::syscall(libc::SYS_sched_setattr, 0, &raw const attributes, 0);
    }
}

/// Take the pages of a part of the program's file out of this process. They come back when read.
pub fn leave(data: &'static [u8]) {
    let page = 4096;
    let start = data.as_ptr().align_offset(page);
    let length = data.len().saturating_sub(start) / page * page;
    if length > 0 {
        // SAFETY: these pages lie within constant data, which is only ever read, so the kernel can
        // take them from the file again at any time
        unsafe {
            libc::madvise(
                data[start..].as_ptr() as *mut _,
                length,
                libc::MADV_DONTNEED,
            );
        }
    }
}
