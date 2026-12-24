// SPDX-License-Identifier: MIT OR Apache-2.0

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Run before mimalloc's own ELF constructor (priority 101 with Clang, default
// with GCC). Even the Rust runtime can allocate before main.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array.00100")]
static ARENA_DEFAULT: extern "C" fn() = {
    extern "C" fn init() {
        use std::ffi::{c_int, c_long};

        unsafe extern "C" {
            fn mi_option_set_default(option: c_int, value: c_long);
        }

        // SAFETY: libmimalloc-sys 0.1.49 bundles mimalloc 3.3.2. Its
        // mimalloc.h assigns mi_option_arena_eager_commit index 4. The
        // setter only updates the static default, leaving environment
        // parsing intact. Reserve arenas and commit pages as needed.
        const ARENA_EAGER_COMMIT: c_int = 4;
        unsafe { mi_option_set_default(ARENA_EAGER_COMMIT, 0) }
    }
    init
};
