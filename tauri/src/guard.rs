// Сторож: замечает, когда Windows сама сделала то, что должен делать Bar, — показала свою панель задач поверх дока
// или открыла свой Alt+Tab, — сразу возвращает как надо и пишет в журнал (crash.log), почему так вышло.
// События окон Windows (SetWinEventHook) — без опроса и без задержки; только чтение, этот процесс пропускается.
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::*;

fn class(h: HWND) -> String { let mut b = [0u16; 64]; let n = unsafe { GetClassNameW(h, &mut b) }; String::from_utf16_lossy(&b[..n.max(0) as usize]) }

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != 0 || child != 0 || h.is_invalid() { return; }
    let alt = || unsafe { GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000 != 0 };
    match ev {
        // Windows 10: EVENT_SYSTEM_SWITCHSTART — открылся Alt+Tab Windows
        0x0014 => crate::alttab::windows_switcher(),
        // EVENT_OBJECT_SHOW: окно стало видимым
        0x8002 => match class(h).as_str() {
            c @ ("Shell_TrayWnd" | "Shell_SecondaryTrayWnd") => crate::taskbar::win_taskbar_shown(h, c),
            // Windows 11: Alt+Tab — окно «Переключение задач» (тот же класс у «Представления задач» — поэтому только при зажатом Alt)
            "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame" if alt() => crate::alttab::windows_switcher(),
            _ => {}
        },
        _ => {}
    }
}

pub fn start() {
    std::thread::spawn(|| unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        for (a, b) in [(0x0014u32, 0x0014u32), (0x8002, 0x8002)] {
            SetWinEventHook(a, b, None, Some(on_event), 0, 0, 2 /* WINEVENT_SKIPOWNPROCESS */);
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 { DispatchMessageW(&m); }
    });
}

/// не чаще раза в `ms` — для журнала: одна и та же причина не должна забивать его
pub fn every(last: &std::sync::atomic::AtomicU64, ms: u64) -> bool {
    let now = crate::ctx::now_ms();
    let prev = last.load(std::sync::atomic::Ordering::Relaxed);
    if now.saturating_sub(prev) < ms { return false; }
    last.store(now, std::sync::atomic::Ordering::Relaxed);
    true
}

/// окно впереди: имя exe и запущено ли с правами администратора (обычной программе Windows не даёт открыть его токен)
pub fn foreground() -> (String, bool) {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::*;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == 0 { return (String::new(), false); }
        if pid == std::process::id() { return ("Bar".into(), false); }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (format!("pid {pid} (нет доступа)"), false) };
        let mut t = HANDLE::default();
        let elevated = OpenProcessToken(p, windows::Win32::Security::TOKEN_QUERY, &mut t).is_err();
        if !elevated { let _ = CloseHandle(t); }
        let mut buf = [0u16; 512]; let mut n = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
            String::from_utf16_lossy(&buf[..n as usize]).rsplit('\\').next().unwrap_or("").to_string()
        } else { format!("pid {pid}") };
        let _ = CloseHandle(p);
        (name, elevated)
    }
}
