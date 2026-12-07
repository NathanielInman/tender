//! `tender-board`: optional Wayland GTK4 layer-shell drawer for `tender`.

#[cfg(target_os = "linux")]
mod anim;
#[cfg(target_os = "linux")]
mod credits_ui;
#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod stage;
#[cfg(target_os = "linux")]
mod theme;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        let code = linux::run();
        std::process::ExitCode::from(code.clamp(0, 255) as u8)
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("tender-board requires Linux Wayland with gtk4-layer-shell");
        std::process::ExitCode::from(1)
    }
}
