pub mod gpu;
pub mod ipc;
pub mod path;
pub mod updater;
pub mod wsm;

/// Configure a `std::process::Command` so console tools (`netsh`, `reg`, `icacls`,
/// `powershell`, `vulkaninfo`) never flash a console window when called from `darwinite-gui.exe`.
pub(crate) fn configure_background_command(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}
