//! Console output for command-line use of a GUI-subsystem binary.
//!
//! Release builds on Windows use the GUI subsystem so no console window pops
//! up next to the app. A side effect is that `homokuzel export ...` run from
//! a terminal prints nothing; attaching to the parent process's console
//! restores the output for command-line runs.

/// Routes stdout/stderr to the terminal that started us, if any. A no-op
/// outside Windows (and harmless when there is no parent console).
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        // SAFETY: AttachConsole takes a plain process id and has no memory
        // preconditions; failure (no parent console) just leaves us detached.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
