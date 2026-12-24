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

        // Eager commit backs a small script with huge pages it never uses.
        // On demand is no slower for small scripts or the broker. A script
        // that fills tens of megabytes takes about a tenth longer, and a
        // first pass over 128 MiB about a third.
        //
        // The crate exports no name for this option. mimalloc.h in
        // libmimalloc-sys 0.1.49 (mimalloc 3.3.2) gives it index 4;
        // arena_commit.rs checks it by name in every build.
        //
        // SAFETY: the setter only writes the option table, allocates nothing
        // and leaves the environment to override the value.
        const ARENA_EAGER_COMMIT: c_int = 4;
        unsafe { mi_option_set_default(ARENA_EAGER_COMMIT, 0) }
    }
    init
};
