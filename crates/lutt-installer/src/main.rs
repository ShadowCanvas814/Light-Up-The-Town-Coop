//! `LUTT-Coop-Setup.exe`: standalone Win32 GUI and CLI installer for LUTT-Coop.
//! Zero external crate dependencies; embeds release `winhttp.dll` at compile time.

mod cli;
mod gui;
mod gui_win32;
mod installer;
mod safety;
mod sha256;
mod steam;
mod vdf;
mod win32;
mod zip_writer;

#[cfg(test)]
mod unit_tests;

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let code = if args.is_empty() {
        win32::detach_standalone_console();
        gui::run_gui()
    } else {
        cli::run_cli(args)
    };
    std::process::exit(code);
}
