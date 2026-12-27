use super::*;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{Shell::*, WindowsAndMessaging::*},
};
static SHARED: OnceLock<Arc<App>> = OnceLock::new();
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn instance() -> Result<bool> {
    unsafe {
        let handle = CreateMutexW(null_mut(), 0, wide("Local\\MacastRust1").as_ptr());
        ensure!(!handle.is_null(), "单实例初始化失败");
        Ok(GetLastError() != ERROR_ALREADY_EXISTS)
    }
}
pub fn floe_running() -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as _;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let end = entry.szExeFile.iter().position(|&x| x == 0).unwrap_or(260);
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("floe.exe") {
                break;
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        ok != 0
    }
}
pub fn message(msg: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(msg).as_ptr(),
            wide(&format!("Macast {VERSION}")).as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}
pub fn open(addr: &str) {
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(addr).as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        );
    }
}
pub fn integration(action: &str) -> Result<()> {
    let script = match action {
        "install" => {
            r#"$link=(New-Object -ComObject WScript.Shell).CreateShortcut($shortcut); $link.TargetPath=$env:MACAST_GUI; $link.Save()"#
        }
        "remove" => r#"if(Test-Path -LiteralPath $shortcut){Remove-Item -LiteralPath $shortcut}"#,
        "enable" => {
            r#"Set-ItemProperty -Path $runKey -Name MacastRust1 -Value ('"'+$env:MACAST_GUI+'" --background')"#
        }
        "disable" => {
            r#"if(Get-ItemProperty -Path $runKey -Name MacastRust1 -ErrorAction SilentlyContinue){Remove-ItemProperty -Path $runKey -Name MacastRust1}"#
        }
        _ => bail!("操作不支持"),
    };
    let init = format!(
        r#"$ErrorActionPreference='Stop'; $shortcut=Join-Path ([Environment]::GetFolderPath('Programs')) 'Macast {VERSION}.lnk'; $runKey='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'; "#
    );
    let status = Command::new("powershell.exe")
        .creation_flags(HIDDEN)
        .env("MACAST_GUI", base().join("Macast.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("{init}{script}"),
        ])
        .status()?;
    ensure!(status.success(), "Windows 设置失败");
    Ok(())
}
unsafe extern "system" fn callback(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let Some(app) = SHARED.get() else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        match msg {
            WM_APP if l as u32 == WM_LBUTTONUP => open(&app.home()),
            WM_APP if l as u32 == WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                for (id, label) in [
                    (1, "打开控制台"),
                    (2, "复制 Floe 链接"),
                    (3, "投屏设备"),
                    (4, "偏好设置"),
                    (5, "退出 Macast"),
                ] {
                    AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
                }
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                let action = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    null_mut(),
                );
                DestroyMenu(menu);
                match action {
                    1 => open(&app.home()),
                    2 => {
                        let snapshot = app.floe.lock().unwrap().clone();
                        if let Some(url) = snapshot["url"].as_str().filter(|s| !s.is_empty()) {
                            if let Err(e) = copy(url) {
                                message(&e.to_string());
                            }
                        } else {
                            message("当前没有 Floe 播放链接")
                        }
                    }
                    3 => open(&format!("{}#cast", app.home())),
                    4 => open(&format!("{}#settings", app.home())),
                    5 => PostQuitMessage(0),
                    _ => (),
                }
            }
            WM_CLOSE => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        0
    }
}
pub fn tray(app: Arc<App>, background: bool) -> Result<()> {
    let _ = SHARED.set(app.clone());
    unsafe {
        let module = GetModuleHandleW(null_mut());
        let class = wide("MacastRustWindow");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.hInstance = module;
        wc.lpszClassName = class.as_ptr();
        wc.lpfnWndProc = Some(callback);
        ensure!(RegisterClassW(&wc) != 0, "窗口注册失败");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            null_mut(),
        );
        ensure!(!hwnd.is_null(), "托盘窗口创建失败");
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as _;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_APP;
        data.hIcon = LoadIconW(module, 1usize as _);
        if data.hIcon.is_null() {
            data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        }
        let tip = wide(&format!("Macast {VERSION} · 投屏控制台"));
        data.szTip[..tip.len()].copy_from_slice(&tip);
        ensure!(Shell_NotifyIconW(NIM_ADD, &data) != 0, "托盘初始化失败");
        if !background {
            open(&app.home());
        }
        let restart = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == restart {
                Shell_NotifyIconW(NIM_ADD, &data);
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Shell_NotifyIconW(NIM_DELETE, &data);
        DestroyWindow(hwnd);
    }
    Ok(())
}
