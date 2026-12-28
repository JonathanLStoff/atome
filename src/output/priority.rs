//! Puts the threads that must never be late ahead of everything else the
//! computer is doing.

/// Asks the system to run the current thread as audio. Asking is all this
/// does: a thread that is refused carries on at the priority it had.
#[cfg(windows)]
pub(crate) fn raise() {
    #[link(name = "avrt")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> isize;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    const TIME_CRITICAL: i32 = 15;

    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0;
    // SAFETY: `task` is NUL-terminated and `index` is a live u32, both outliving the call; the
    // pseudo handle of the current thread is always valid.
    unsafe {
        if AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) == 0 {
            SetThreadPriority(GetCurrentThread(), TIME_CRITICAL);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn raise() {}
