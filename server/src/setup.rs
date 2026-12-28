//! Installs the downloaded server for this Windows user: `ambra` in every new terminal, and
//! the server running. Double-clicking the download does the same, since it opens in a console
//! of its own that closes with it.
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::{Foundation::*, System::{Console::GetConsoleProcessList, Registry::*}, UI::WindowsAndMessaging::*};

/// Whether this program is alone in its console: opened from Explorer, not typed in a terminal.
pub fn double_clicked() -> bool {
    let mut processes = [0u32; 2];
    unsafe { GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 }
}

/// Installs, and keeps the window open so the outcome can be read.
pub async fn install_from_explorer() -> i32 {
    println!("Installing Ambra Server…\n");
    let result = install().await;
    match &result {
        Ok(message) => println!("\n{message}"),
        Err(error) => eprintln!("\nCould not install Ambra Server: {error}"),
    }
    println!("\nPress Enter to close this window.");
    let _ = std::io::stdin().read_line(&mut String::new());
    i32::from(result.is_err())
}

/// The desktop app installs and looks for the server here too.
fn directory() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA").filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join("Ambra").join("bin"))
        .ok_or_else(|| "Could not find this user's local app data folder".into())
}

pub async fn install() -> Result<String, String> {
    let directory = directory()?;
    let executable = directory.join("ambra.exe");
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    let installed = matches!((current.canonicalize(), executable.canonicalize()), (Ok(current), Ok(installed)) if current == installed);
    if !installed {
        std::fs::create_dir_all(&directory).map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        copy(&current, &executable).map_err(|error| format!("could not write {}: {error}", executable.display()))?;
    }
    add_to_path(&directory.display().to_string())?;
    // Started by the installed copy, so that is the one `ambra update` replaces. Its output goes
    // to this console; a pipe would be held open by the server it leaves running.
    let status = Command::new(&executable).arg(if installed { "start" } else { "restart" }).status().map_err(|error| error.to_string())?;
    if !status.success() { return Err("the server is installed, but did not start".into()); }
    Ok("Ambra Server is installed. Open a new terminal to use the `ambra` command, or manage it from the AMBRA app under Settings, Connection.".into())
}

/// Windows won't overwrite a program that is running, but it lets one be renamed.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let (new, old) = (to.with_extension("new"), to.with_extension("old"));
    std::fs::copy(from, &new)?;
    let _ = std::fs::remove_file(&old);
    if to.exists() { std::fs::rename(to, &old)?; }
    std::fs::rename(&new, to).inspect_err(|_| { let _ = std::fs::rename(&old, to); })
}

/// `path` with `directory` at its end, or `None` when it already has it.
fn with_directory(path: &str, directory: &str) -> Option<String> {
    let same = |entry: &str| entry.trim().trim_end_matches('\\').eq_ignore_ascii_case(directory.trim_end_matches('\\'));
    if path.split(';').any(same) { return None; }
    let path = path.trim_end_matches(';');
    Some(if path.is_empty() { directory.into() } else { format!("{path};{directory}") })
}

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain(Some(0)).collect() }

/// Adds the directory to this user's PATH, leaving the rest exactly as written, `%variables%` included.
fn add_to_path(directory: &str) -> Result<(), String> {
    let failed = |code: u32| format!("could not add {directory} to PATH: {}", std::io::Error::from_raw_os_error(code as i32));
    let (key, name) = (wide("Environment"), wide("Path"));
    let mut kind = REG_EXPAND_SZ;
    let mut size = 0u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let found = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), flags, &mut kind, std::ptr::null_mut(), &mut size) };
    let path = match found {
        ERROR_FILE_NOT_FOUND => { kind = REG_EXPAND_SZ; String::new() }
        ERROR_SUCCESS => {
            let mut value = vec![0u16; (size as usize).div_ceil(2)];
            let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), flags, &mut kind, value.as_mut_ptr().cast(), &mut size) };
            if read != ERROR_SUCCESS { return Err(failed(read)); }
            let length = value.iter().position(|unit| *unit == 0).unwrap_or(value.len());
            // Written back whole, so it has to be read whole.
            String::from_utf16(&value[..length]).map_err(|_| format!("could not add {directory} to PATH: it holds invalid text"))?
        }
        error => return Err(failed(error)),
    };
    let Some(path) = with_directory(&path, directory) else { return Ok(()) };
    let value = wide(&path);
    let written = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kind, value.as_ptr().cast(), (value.len() * 2) as u32) };
    if written != ERROR_SUCCESS { return Err(failed(written)); }
    // Explorer then gives the new PATH to the terminals it opens.
    let area = wide("Environment");
    unsafe { SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, area.as_ptr() as LPARAM, SMTO_ABORTIFHUNG, 2000, std::ptr::null_mut()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::with_directory;

    #[test]
    fn adds_itself_to_path_once_and_keeps_the_rest() {
        let ours = r"C:\Users\a\AppData\Local\Ambra\bin";
        assert_eq!(with_directory("", ours).as_deref(), Some(ours));
        assert_eq!(with_directory(r"%USERPROFILE%\bin;", ours), Some(format!(r"%USERPROFILE%\bin;{ours}")));
        assert_eq!(with_directory(&format!(r"C:\x;{}\;C:\y", ours.to_uppercase()), ours), None);
    }
}
