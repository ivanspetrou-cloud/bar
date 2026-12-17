// Движок окон (процесс WebView2 «browser») может зависнуть насмерть: так было, когда игра заняла почти всю память
// Windows. Он не падает, поэтому WebView2 ничего не сообщает, а нотч, доки и Alt+Tab застывают (Bar при этом «работает»).
// Раз в 5 с проверяем, отвечает ли окно движка внутри нотча; молчит полминуты подряд — или процесс движка умер —
// Bar завершает движок и перезапускается сам: новая копия ждёт, пока старая закроется.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ctx;

pub const WAIT_ARG: &str = "--restart-after=";
static RESTARTING: AtomicBool = AtomicBool::new(false);
/// Bar закрывается сам (выход, обновление): движок закрывается вместе с ним — это не сбой
pub static EXITING: AtomicBool = AtomicBool::new(false);

/// новая копия после перезапуска: дождаться, пока старая закроется (до 15 с)
pub fn wait_previous() {
    let Some(pid) = std::env::args().find_map(|a| a.strip_prefix(WAIT_ARG).and_then(|p| p.parse::<u32>().ok())) else { return };
    unsafe { if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) { WaitForSingleObject(h, 15_000); let _ = CloseHandle(h); } }
}

/// окно движка внутри окна Bar (класс Chrome_WidgetWin_1, процесс не Bar) и процесс движка
fn engine_window(label: &str) -> Option<(HWND, u32)> {
    let top = crate::shell::hwnd_of(label);
    if top.is_invalid() { return None; }
    let me = std::process::id();
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let f = &mut *(lp.0 as *mut (isize, u32, u32));
        let mut b = [0u16; 32];
        let n = GetClassNameW(h, &mut b);
        if String::from_utf16_lossy(&b[..n.max(0) as usize]) == "Chrome_WidgetWin_1" {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && pid != f.2 { f.0 = h.0 as isize; f.1 = pid; return false.into(); }
        }
        true.into()
    }
    let mut st = (0isize, 0u32, me);
    unsafe { let _ = EnumChildWindows(Some(top), Some(each), LPARAM(&mut st as *mut _ as isize)); }
    (st.0 != 0).then(|| (HWND(st.0 as *mut _), st.1))
}

pub fn start() {
    std::thread::Builder::new().name("bar-revive".into()).spawn(|| {
        std::thread::sleep(Duration::from_secs(20)); // окна ещё создаются
        let mut silent = 0u32;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let Some((h, pid)) = engine_window("main") else { silent = 0; continue };
            let mut r = 0usize;
            let ok = unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 3000, Some(&mut r)).0 != 0 };
            silent = if ok { 0 } else { silent + 1 };
            if EXITING.load(Ordering::Relaxed) { return; }
            if silent >= 6 { restart(&format!("движок окон не отвечает полминуты (процесс {pid})"), Some(pid)); return; }
        }
    }).ok();
}

/// процесс движка закрылся сам (упал) — окна Bar без него пустые
pub fn engine_exited() { if EXITING.load(Ordering::Relaxed) { return; } std::thread::spawn(|| restart("процесс движка окон закрылся", None)); }

fn restart(why: &str, engine: Option<u32>) {
    if RESTARTING.swap(true, Ordering::Relaxed) { return; }
    // не по кругу: если и после перезапуска то же самое через минуту-другую — хватит (не чаще 3 раз за 10 минут)
    let f = ctx::data_dir().join("restarts.txt");
    let now = ctx::now_ms();
    let mut list: Vec<u64> = std::fs::read_to_string(&f).unwrap_or_default().split_whitespace().filter_map(|x| x.parse().ok()).filter(|&t| now.saturating_sub(t) < 600_000).collect();
    if list.len() >= 3 { ctx::log(&format!("{why} — перезапускать не стал: уже 3 раза за 10 минут (мало памяти?)")); return; }
    list.push(now);
    let _ = std::fs::write(&f, list.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(" "));
    ctx::log(&format!("{why} — Bar перезапускается"));
    // зависший движок держит папку данных — завершить его, иначе новая копия не создаст окна
    if let Some(pid) = engine { unsafe { if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) { let _ = TerminateProcess(p, 1); let _ = CloseHandle(p); } } }
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().unwrap_or_default();
    let started = std::process::Command::new(exe).arg(format!("{WAIT_ARG}{}", std::process::id())).arg(crate::shell::AUTOSTART_ARG).creation_flags(0x0000_0008).spawn().is_ok(); // DETACHED_PROCESS
    if !started { ctx::log("перезапуск не удался: не запустилась новая копия"); RESTARTING.store(false, Ordering::Relaxed); return; }
    // выйти как обычно (вернуть панель задач Windows); не вышло за 4 с — закрыться принудительно
    std::thread::spawn(|| { std::thread::sleep(Duration::from_secs(4)); std::process::exit(0); });
    crate::quit(ctx::app());
}
