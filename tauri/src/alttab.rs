// Свой переключатель окон по Alt+Tab — в дизайне Bar (страница alttab.html).
// Клавиши перехватывает низкоуровневый хук клавиатуры (WH_KEYBOARD_LL): пока держите Alt, Tab / Shift+Tab / стрелки
// двигают выделение, Esc — отмена, отпустили Alt или Enter — открыть выбранное окно.
// Перехватывает всегда, когда включён (и в играх). Над окнами администратора (Steam и игры, запущенные им) Windows
// не даёт обычной программе видеть клавиши — для них есть помощник с правами администратора (тот же Bar.exe
// с ключом --alttab-helper, запускается задачей Планировщика): он ловит клавиши везде и передаёт их сюда.
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ctx;

pub const LABEL: &str = "alttab";
static OPEN: AtomicBool = AtomicBool::new(false);
/// страница переключателя загрузилась и отвечает — только тогда перехватываем (иначе Alt+Tab Windows)
static READY: AtomicBool = AtomicBool::new(false);
static PICKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TX: OnceLock<Mutex<Sender<Ev>>> = OnceLock::new();
#[derive(Debug)]
enum Ev { Open(i32), Move(i32), Up, Down, Commit, Cancel }

/// настройки переключателя (общие для Rust и страницы)
pub fn cfg() -> Value {
    let t = ctx::sh().settings.get("alttab");
    // view: thumbs | icons | list; size: s | m | l; monitor: all | here; game: перехватывать ли в игре
    let mut c = json!({ "on": true, "view": "thumbs", "size": "m", "monitor": "all", "minimized": true, "game": false, "dim": true, "titles": true, "screen": "primary" });
    if let Some(o) = t.as_object() { for (k, v) in o { c[k] = v.clone(); } }
    c
}
/// перехватывать ли сейчас — считается в фоне 5 раз в секунду; сам перехватчик только читает этот флаг
/// (если перехватчик клавиш медлит, Windows молча его отключает — и открывался Alt+Tab Windows)
static ALLOW: AtomicBool = AtomicBool::new(false);
fn compute_allow() -> bool {
    let c = cfg();
    if c["on"] == false || !READY.load(Ordering::Relaxed) { return false; }
    true
}
fn enabled() -> bool { ALLOW.load(Ordering::Relaxed) }

/// работает помощник с правами администратора — тогда клавиши ловит он, а свой перехватчик молчит
static HELPER_ON: AtomicBool = AtomicBool::new(false);
/// этот процесс — сам помощник: события не в очередь, а сообщением основному Bar
static IS_HELPER: AtomicBool = AtomicBool::new(false);
static SINK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
const WM_AT_EV: u32 = WM_APP + 1;      // помощник → Bar: событие (wParam — код, lParam — значение)
const WM_AT_ALLOW: u32 = WM_APP + 10;  // Bar → помощник: перехватывать ли
const WM_AT_FOCUS: u32 = WM_APP + 11;  // Bar → помощник: вывести окно вперёд (у помощника есть права и над окнами администратора)
const WM_AT_QUIT: u32 = WM_APP + 12;   // Bar → помощник: закрыться
const WM_AT_CLOSED: u32 = WM_APP + 13; // Bar → помощник: переключатель закрыт (выбрали мышью)
const WM_AT_REHOOK: u32 = WM_APP + 14; // Bar → помощник / своему потоку перехватчика: поставить перехватчик заново
const WM_AT_ALTQ: u32 = WM_APP + 15;   // Bar → помощник: зажат ли Alt (ответ 1 / 0)
/// поток перехватчика клавиш в этом процессе — ему шлём WM_AT_REHOOK
static HOOK_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Перехватчик клавиш (WH_KEYBOARD_LL) — заново, сначала новый, потом снять старый (без «дыры», когда нет ни одного).
/// Windows молча снимает перехватчик, если он хоть раз не ответил вовремя (ПК подвис, игра грузится, Bar выгружен из памяти),
/// и тогда Alt+Tab открывает Windows — пока перехватчик не поставят снова.
unsafe fn rehook(hook: &mut Option<HHOOK>) -> bool {
    let inst = GetModuleHandleW(None).unwrap_or_default();
    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb), Some(inst.into()), 0) {
        Ok(n) => { if let Some(o) = hook.replace(n) { let _ = UnhookWindowsHookEx(o); } true }
        Err(e) => { if hook.is_none() { ctx::log(&format!("Alt+Tab: перехватчик клавиш не установился: {e}")); } false }
    }
}
/// переключатель открыт? Если Alt уже не зажат — значит, отпускание Alt не дошло (перехватчик сняли, пока он был открыт):
/// сбросить, иначе перехватчик больше никогда не ставился бы заново и Alt+Tab Bar не работал до перезапуска
fn open_now() -> bool {
    if OPEN.load(Ordering::Relaxed) && !key_down(VK_MENU) {
        OPEN.store(false, Ordering::Relaxed);
        send(Ev::Cancel); // в помощнике — сообщением основному Bar: переключатель на экране закроет он
        ctx::log("Alt+Tab: переключатель «завис» открытым (отпускание Alt не дошло) — сброшен");
    }
    OPEN.load(Ordering::Relaxed)
}
/// поток перехватчика: повыше приоритет — чтобы отвечать Windows вовремя даже под нагрузкой (игра, загрузка)
fn hook_thread_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
    unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL); }
}

/// Сторож заметил Alt+Tab Windows — значит, Bar его не перехватил. Пишем причину и чиним, что можно, сразу
pub fn windows_switcher() {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if IS_HELPER.load(Ordering::Relaxed) || !crate::guard::every(&LAST, 1000) { return; }
    let c = cfg();
    if c["on"] == false { return; }
    let (fg, elevated) = crate::guard::foreground();
    let why = if !READY.load(Ordering::Relaxed) {
        "страница переключателя Bar ещё не загрузилась".to_string()
    } else if let Some(h) = helper_hwnd() {
        unsafe { let _ = PostMessageW(Some(h), WM_AT_REHOOK, WPARAM(0), LPARAM(0)); }
        "не сработал перехватчик помощника с правами администратора — поставлен заново".to_string()
    } else if elevated {
        format!("окно впереди запущено с правами администратора, а помощника нет (галочка «Окна администратора»={})", c["admin"] == true)
    } else {
        let tid = HOOK_TID.load(Ordering::Relaxed);
        if tid != 0 { unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(tid, WM_AT_REHOOK, WPARAM(0), LPARAM(0)); } }
        "не сработал перехватчик клавиш (Windows снимает его, если Bar хоть раз не ответил вовремя) — поставлен заново".to_string()
    };
    ctx::log(&format!("Alt+Tab Windows открылся вместо Bar: {why}; окно впереди: {fg}"));
}
fn send(e: Ev) {
    if IS_HELPER.load(Ordering::Relaxed) {
        let (code, v) = match e { Ev::Open(d) => (0, d), Ev::Move(d) => (1, d), Ev::Up => (2, 0), Ev::Down => (3, 0), Ev::Commit => (4, 0), Ev::Cancel => (5, 0) };
        let sink = SINK.load(Ordering::Relaxed);
        if sink != 0 { unsafe { let _ = PostMessageW(Some(HWND(sink as *mut _)), WM_AT_EV, WPARAM(code), LPARAM(v as isize)); } }
        return;
    }
    if let Some(t) = TX.get() { let _ = t.lock().unwrap().send(e); }
}
/// Зажат ли Alt. Пока впереди окно администратора (игра из Steam), Windows не показывает Bar с обычными правами
/// нажатые клавиши — Alt «не зажат», и переключатель закрывался через секунду, хотя Alt держали. Тогда спрашиваем
/// помощника с правами администратора: ему видно (молчит дольше 200 мс — считаем, что не зажат)
fn alt_held() -> bool {
    if key_down(VK_MENU) { return true; }
    let Some(h) = helper_hwnd() else { return false };
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(h, WM_AT_ALTQ, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut r)).0 != 0 && r == 1 }
}
fn key_down(vk: VIRTUAL_KEY) -> bool { unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 } }

unsafe extern "system" fn kb(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // помощник с правами администратора работает — клавиши ловит он
    if code == HC_ACTION as i32 && !(HELPER_ON.load(Ordering::Relaxed) && !IS_HELPER.load(Ordering::Relaxed)) {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        // свои нажатия Bar (метка KEY_TAG) пропускаем; чужие программные — как обычные
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0 && k.dwExtraInfo == bar_agent::win::KEY_TAG;
        let vk = VIRTUAL_KEY(k.vkCode as u16);
        if !injected {
            if OPEN.load(Ordering::Relaxed) {
                let shift = key_down(VK_SHIFT);
                let mine = match vk {
                    VK_TAB => { if !up { send(Ev::Move(if shift { -1 } else { 1 })); } true }
                    VK_LEFT => { if !up { send(Ev::Move(-1)); } true }
                    VK_RIGHT => { if !up { send(Ev::Move(1)); } true }
                    VK_UP => { if !up { send(Ev::Up); } true }
                    VK_DOWN => { if !up { send(Ev::Down); } true }
                    VK_ESCAPE => { if !up { OPEN.store(false, Ordering::Relaxed); send(Ev::Cancel); } true }
                    VK_RETURN => { if !up { OPEN.store(false, Ordering::Relaxed); send(Ev::Commit); } true }
                    VK_LMENU | VK_RMENU | VK_MENU => { if up { OPEN.store(false, Ordering::Relaxed); send(Ev::Commit); } false } // отпускание Alt не глотаем
                    _ => false,
                };
                if mine { return LRESULT(1); }
            } else if vk == VK_TAB && !up && k.flags.0 & LLKHF_ALTDOWN.0 != 0 && !key_down(VK_CONTROL) && !key_down(VK_LWIN) && !key_down(VK_RWIN) && enabled() {
                OPEN.store(true, Ordering::Relaxed);
                // «пустая» клавиша, пока Alt зажат: окно впереди не уйдёт в режим меню, когда Alt отпустят
                keybd_event(0x88, 0, KEYBD_EVENT_FLAGS(0), bar_agent::win::KEY_TAG); keybd_event(0x88, 0, KEYEVENTF_KEYUP, bar_agent::win::KEY_TAG);
                send(Ev::Open(if key_down(VK_SHIFT) { -1 } else { 1 }));
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// окна для переключателя — по порядку «последние сверху» (порядок окон Windows)
fn windows_list(mon: Option<(i32, i32, i32, i32)>) -> Vec<Value> {
    let c = cfg();
    let Ok(rows) = ctx::sh().fast.call_t("taskwins", "", 3000) else { return vec![] };
    let me = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    rows.as_array().cloned().unwrap_or_default().iter().filter_map(|r| {
        let p: Vec<&str> = r.as_str()?.split('|').collect();
        if p.len() < 7 { return None; }
        let (exe, title) = (p[2], p[6..].join("|"));
        if exe.is_empty() || exe.to_lowercase() == me { return None; }
        let min = p[3] == "1";
        if min && c["minimized"] == false { return None; }
        if let Some(m) = mon {
            let r: Vec<i32> = p[5].split(',').filter_map(|x| x.parse().ok()).collect();
            if r.len() == 4 && (r[0], r[1]) != (m.0, m.1) { return None; }
        }
        Some(json!({ "hwnd": p[0].parse::<i64>().unwrap_or(0), "pid": p[1].parse::<i64>().unwrap_or(0), "exe": exe, "min": min, "active": p[4] == "1", "title": title }))
    }).collect()
}

/// монитор, где сейчас работают: под окном впереди, иначе под курсором
fn work_monitor() -> Option<tauri::Monitor> {
    let app = ctx::app();
    let w = app.get_webview_window(LABEL)?;
    let all = w.available_monitors().ok()?;
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe {
        let fg = GetForegroundWindow();
        let mut rc = windows::Win32::Foundation::RECT::default();
        if !fg.is_invalid() && GetWindowRect(fg, &mut rc).is_ok() && rc.right > rc.left { p.x = (rc.left + rc.right) / 2; p.y = (rc.top + rc.bottom) / 2; } else { let _ = GetCursorPos(&mut p); }
    }
    all.iter().find(|m| { let (x, y, s) = (m.position().x, m.position().y, m.size()); p.x >= x && p.y >= y && p.x < x + s.width as i32 && p.y < y + s.height as i32 }).cloned()
        .or_else(|| w.primary_monitor().ok().flatten())
}

fn show(on: bool) {
    let Some(w) = ctx::app().get_webview_window(LABEL) else { return };
    let Ok(h) = w.hwnd() else { return };
    let h = HWND(h.0 as *mut _);
    unsafe {
        if on {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        } else { let _ = ShowWindow(h, SW_HIDE); }
    }
}

/// последние события переключателя — в журнал, если он «завис» на экране
static TRAIL: Mutex<Vec<String>> = Mutex::new(Vec::new());
fn trail(x: String) { let mut t = TRAIL.lock().unwrap(); t.push(format!("{} {}", ctx::now_ms() % 100_000, x)); let n = t.len(); if n > 12 { t.drain(..n - 12); } }
fn visible() -> bool { ctx::app().get_webview_window(LABEL).and_then(|w| w.hwnd().ok()).map_or(false, |h| unsafe { IsWindowVisible(HWND(h.0 as *mut _)).as_bool() }) }
/// Переключатель на экране, а Alt не зажат больше секунды, — значит, закрытие потерялось (помощник перезапустился, пока он
/// был открыт, и т. п.). Окно во весь монитор поверх всего, хоть и прозрачное, забирало мышь — док и окна под ним не открывались
fn stuck_check(since: &mut Option<std::time::Instant>) {
    if !visible() || alt_held() { *since = None; return; }
    let t = *since.get_or_insert_with(std::time::Instant::now);
    if t.elapsed() < Duration::from_millis(1200) { return; }
    *since = None;
    let tr = TRAIL.lock().unwrap().join(", ");
    ctx::log(&format!("Alt+Tab: переключатель остался на экране без Alt — закрыт (открыт={} помощник={}; события: {tr})", OPEN.load(Ordering::Relaxed), HELPER_ON.load(Ordering::Relaxed)));
    OPEN.store(false, Ordering::Relaxed);
    if let Some(h) = helper_hwnd() { unsafe { let _ = PostMessageW(Some(h), WM_AT_CLOSED, WPARAM(0), LPARAM(0)); } }
    // не «at-commit»: страница ответила бы «выбором», а он, придя позже, закрыл бы уже следующий Alt+Tab
    ctx::emit_to(LABEL, "at-reset", json!(null));
    show(false);
}

/// сколько раз подряд страница не ответила на отпущенный Alt
static UNANSWERED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Загрузить страницу переключателя заново. Пока она не готова, Bar не перехватывает Alt+Tab — работает переключатель Windows.
/// Не загрузилась (нет памяти) — пробуем снова, пока не получится
pub fn reload_page() {
    static BUSY: AtomicBool = AtomicBool::new(false);
    READY.store(false, Ordering::Relaxed);
    OPEN.store(false, Ordering::Relaxed);
    UNANSWERED.store(0, Ordering::Relaxed);
    if BUSY.swap(true, Ordering::Relaxed) { return; }
    std::thread::spawn(|| {
        if let Some(h) = helper_hwnd() { unsafe { let _ = PostMessageW(Some(h), WM_AT_CLOSED, WPARAM(0), LPARAM(0)); } }
        show(false);
        loop {
            std::thread::sleep(Duration::from_millis(300));
            crate::webview::reload(LABEL);
            for _ in 0..100 { if READY.load(Ordering::Relaxed) { break; } std::thread::sleep(Duration::from_millis(100)); }
            if READY.load(Ordering::Relaxed) { break; }
        }
        BUSY.store(false, Ordering::Relaxed);
        ctx::log("Alt+Tab: страница переключателя снова работает");
    });
}

fn worker(rx: std::sync::mpsc::Receiver<Ev>) {
    for e in rx {
        trail(format!("{e:?}"));
        match e {
            Ev::Open(dir) => {
                let Some(w) = ctx::app().get_webview_window(LABEL) else { continue };
                let work = work_monitor();
                // как у Windows — на основном мониторе (или там, где активное окно — по настройке)
                let m = if cfg()["screen"] == "active" { work.clone() } else { w.primary_monitor().ok().flatten().or_else(|| work.clone()) };
                let here = if cfg()["monitor"] == "here" { work.as_ref().map(|m| (m.position().x, m.position().y, m.size().width as i32, m.size().height as i32)) } else { None };
                if let Some(m) = &m {
                    if let Ok(hw) = w.hwnd() { unsafe { let _ = SetWindowPos(HWND(hw.0 as *mut _), Some(HWND_TOPMOST), m.position().x, m.position().y, m.size().width as i32, m.size().height as i32, SWP_NOACTIVATE); } }
                }
                let list = windows_list(here);
                ctx::emit_to(LABEL, "at-open", json!({ "list": list, "dir": dir, "cfg": cfg() }));
                show(true);
            }
            Ev::Move(d) => ctx::emit_to(LABEL, "at-move", json!(d)),
            Ev::Up => ctx::emit_to(LABEL, "at-move", json!("up")),
            Ev::Down => ctx::emit_to(LABEL, "at-move", json!("down")),
            Ev::Commit | Ev::Cancel => {
                ctx::emit_to(LABEL, "at-commit", json!(matches!(e, Ev::Commit)));
                // страховка: страница не ответила за 1,5 с — прячем переключатель сами
                let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
                std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(1500)); if PICKED.load(Ordering::Relaxed) >= seq { return; }
                    let n = UNANSWERED.fetch_add(1, Ordering::Relaxed) + 1;
                    if OPEN.load(Ordering::Relaxed) { return; }
                    show(false);
                    // дважды подряд — страница не «задумалась», а не работает: без этого Alt+Tab не работал до перезапуска Bar
                    if n >= 2 { ctx::log("Alt+Tab: страница переключателя не отвечает — загружаю заново"); reload_page(); }
                });
            }
        }
    }
}

pub fn start(app: &tauri::AppHandle) {
    // окно — заранее и скрытым: показ по Alt+Tab мгновенный
    let w = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("alttab.html".into())).additional_browser_args(crate::webview::args())
        .title("Bar — окна").decorations(false).transparent(true).always_on_top(true).skip_taskbar(true).resizable(false)
        .shadow(false).focused(false).visible(false).disable_drag_drop_handler().build();
    if let Ok(w) = &w {
        crate::webview::attach(w);
        if let Ok(h) = w.hwnd() { unsafe {
            let h = HWND(h.0 as *mut _);
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize);
        } }
    }
    let (tx, rx) = channel();
    let _ = TX.set(Mutex::new(tx));
    std::thread::spawn(move || worker(rx));
    { let c = cfg(); ctx::log(&format!("Alt+Tab: включён={} окна администратора={}", c["on"] != false, c["admin"] == true)); }
    std::thread::spawn(|| { let mut since = None; loop {
        stuck_check(&mut since);
        let allow = compute_allow();
        ALLOW.store(allow, Ordering::Relaxed);
        // помощник с правами администратора: есть ли он, и передать ему «перехватывать ли»
        let h = helper_hwnd();
        if h.is_some() != HELPER_ON.load(Ordering::Relaxed) { ctx::log(if h.is_some() { "Alt+Tab: помощник с правами администратора работает" } else { "Alt+Tab: помощник с правами администратора закрылся" }); }
        HELPER_ON.store(h.is_some(), Ordering::Relaxed);
        if h.is_none() && allow { note_elevated_foreground(); }
        // помощник закрылся (упал, его закрыли) при включённых «Окнах администратора» — запустить снова (не чаще раза в 20 с)
        if h.is_none() && cfg()["admin"] == true && !CREATING.load(Ordering::Relaxed) {
            static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if crate::guard::every(&LAST, 20_000) { std::thread::spawn(run_helper_task); }
        }
        if let Some(h) = h { unsafe { let _ = PostMessageW(Some(h), WM_AT_ALLOW, WPARAM(allow as usize), LPARAM(0)); } }
        std::thread::sleep(Duration::from_millis(200));
    } });
    start_sink();
    // помощника запускает цикл выше (и снова — если он закрылся)
    std::thread::spawn(|| unsafe {
        hook_thread_priority();
        HOOK_TID.store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::Relaxed);
        let mut hook = None;
        rehook(&mut hook);
        // раз в 10 с — заново: если Windows молча сняла перехватчик, он вернётся сам; сторож заметит Alt+Tab Windows — сразу
        let _ = SetTimer(None, 0, 10_000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if (msg.message == WM_TIMER || msg.message == WM_AT_REHOOK) && msg.hwnd.is_invalid() {
                if !open_now() { rehook(&mut hook); }
                continue;
            }
            let _ = TranslateMessage(&msg); DispatchMessageW(&msg);
        }
    });
}

pub fn handle(ch: &str, a: &[Value]) -> Value {
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    match ch {
        "at-get" => cfg(),
        "at-set" => {
            let before = cfg();
            let mut t = before.clone();
            if let Some(o) = arg(0).as_object() { for (k, v) in o { t[k] = v.clone(); } }
            ctx::sh().settings.put("alttab", t);
            let now = cfg();
            // окна администратора: включили — один раз создать задачу (Windows спросит разрешение) и запустить помощника
            if now["admin"] != before["admin"] {
                if now["admin"] == true {
                    std::thread::spawn(|| { CREATING.store(true, Ordering::Relaxed); if create_helper_task() { run_helper_task(); } else { let mut c = cfg(); c["admin"] = json!(false); ctx::sh().settings.put("alttab", c); } CREATING.store(false, Ordering::Relaxed); });
                } else if let Some(h) = helper_hwnd() { unsafe { let _ = PostMessageW(Some(h), WM_AT_QUIT, WPARAM(0), LPARAM(0)); } }
            }
            cfg()
        }
        // выбор сделан: окно — вперёд, переключатель прячется после своей анимации
        "at-ready" => { READY.store(true, Ordering::Relaxed); Value::Null }
        "at-pick" => {
            OPEN.store(false, Ordering::Relaxed);
            UNANSWERED.store(0, Ordering::Relaxed);
            PICKED.store(SEQ.load(Ordering::Relaxed).max(PICKED.load(Ordering::Relaxed)), Ordering::Relaxed);
            // как Alt+Tab самой Windows — SwitchToThisWindow, без нажатий клавиш: «нажатый» Alt сбивал состояние Alt,
            // если его уже снова держали, и следующий Tab открывал Alt+Tab Windows
            trail(format!("pick {}", arg(0)));
            let helper = helper_hwnd();
            if let Some(hp) = helper { unsafe { let _ = PostMessageW(Some(hp), WM_AT_CLOSED, WPARAM(0), LPARAM(0)); } }
            if let Some(h) = arg(0).as_i64().filter(|&h| h != 0) {
                // окно администратора (Steam, игра) выводит вперёд помощник — у него есть на это права
                match helper { Some(hp) => unsafe { let _ = PostMessageW(Some(hp), WM_AT_FOCUS, WPARAM(h as usize), LPARAM(0)); }, None => { focus_window(h); } }
            }
            std::thread::spawn(|| { std::thread::sleep(Duration::from_millis(170)); if !OPEN.load(Ordering::Relaxed) { show(false); } });
            Value::Null
        }
        "at-thumbs" => {
            let ids: Vec<String> = arg(0).as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).take(24).map(|x| x.to_string()).collect()).unwrap_or_default();
            if ids.is_empty() { return json!({}); }
            let rows = ctx::sh().act.call_t("winthumbs", &format!("s:{}", ids.join(",")), 8000).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
            let mut o = serde_json::Map::new();
            for r in rows { if let Some((h, b)) = r.as_str().and_then(|x| x.split_once('|')) { if b.len() > 100 { o.insert(h.to_string(), json!(format!("data:image/jpeg;base64,{}", b))); } } }
            Value::Object(o)
        }
        "at-close" => { if let Some(h) = arg(0).as_i64() { let _ = ctx::sh().act.call_t("closewin", &h.to_string(), 3000); } Value::Null }
        _ => Value::Null,
    }
}

// ---------- вывести окно вперёд (как Alt+Tab самой Windows) ----------
/// Вывести окно вперёд так же, как это делает Alt+Tab Bar, — через помощника с правами администратора, если он есть:
/// из дока поверх игры на весь экран обычный способ не срабатывал (окно не поднималось), а Alt+Tab — срабатывал
pub fn focus_like_switcher(h: i64) -> bool {
    if h == 0 { return false; }
    let Some(hp) = helper_hwnd() else { return false };
    // ждём ответа: помощник говорит, вышло ли окно вперёд, — если нет, Bar пробует своим способом
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(hp, WM_AT_FOCUS, WPARAM(h as usize), LPARAM(1), SMTO_ABORTIFHUNG, 1500, Some(&mut r)).0 != 0 && r == 1 }
}
/// Вывести окно вперёд; true — оно впереди. Сначала способ Alt+Tab (при отпускании Alt он срабатывает сразу).
/// Если кнопки не держат (клик в доке), Windows этот способ запрещает — тогда «пустое» нажатие Alt даёт право
/// на передний план, а дальше обычный вывод вперёд и вывод через очередь ввода окна, которое сейчас впереди.
fn focus_window(h: i64) -> bool {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    unsafe {
        let w = HWND(h as isize as *mut _);
        if !IsWindow(Some(w)).as_bool() { return false; }
        let done = || GetForegroundWindow() == w;
        if IsIconic(w).as_bool() { let _ = ShowWindow(w, SW_RESTORE); }
        SwitchToThisWindow(w, true);
        if done() { return true; }
        let _ = SetForegroundWindow(w);
        if done() { return true; }
        if !key_down(VK_MENU) { alt_tap(); }
        let _ = SetForegroundWindow(w);
        if done() { return true; }
        let me = GetCurrentThreadId();
        let fg_tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let to_tid = GetWindowThreadProcessId(w, None);
        let a1 = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, true).as_bool();
        let a2 = to_tid != 0 && to_tid != me && to_tid != fg_tid && AttachThreadInput(me, to_tid, true).as_bool();
        let _ = BringWindowToTop(w);
        let _ = SetForegroundWindow(w);
        if a1 { let _ = AttachThreadInput(me, fg_tid, false); }
        if a2 { let _ = AttachThreadInput(me, to_tid, false); }
        if done() { return true; }
        std::thread::sleep(Duration::from_millis(60));
        done()
    }
}
/// Alt с неназначенной клавишей 0x88 внутри: право на передний план без режима меню у активного окна
fn alt_tap() {
    let k = |vk: u16, up: bool| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } } };
    unsafe { let _ = SendInput(&[k(0x12, false), k(0x88, false), k(0x88, true), k(0x12, true)], std::mem::size_of::<INPUT>() as i32); }
}

// ---------- окно-приёмник в основном Bar: события от помощника ----------
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn find_msg_window(class: &str) -> Option<HWND> {
    let c = wide(class);
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, windows::core::PCWSTR(c.as_ptr()), windows::core::PCWSTR::null()).ok().filter(|h| !h.is_invalid()) }
}
fn helper_hwnd() -> Option<HWND> { find_msg_window("BarAltTabHelper") }
fn sink_hwnd() -> Option<HWND> { find_msg_window("BarAltTabSink") }
unsafe extern "system" fn sinkproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_AT_EV {
        let v = lp.0 as i32;
        let e = match wp.0 { 0 => Ev::Open(v), 1 => Ev::Move(v), 2 => Ev::Up, 3 => Ev::Down, 4 => Ev::Commit, _ => Ev::Cancel };
        if let Some(t) = TX.get() { let _ = t.lock().unwrap().send(e); }
        return LRESULT(0);
    }
    DefWindowProcW(h, m, wp, lp)
}
fn start_sink() {
    std::thread::spawn(|| unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cls = wide("BarAltTabSink");
        let wc = WNDCLASSW { lpfnWndProc: Some(sinkproc), hInstance: inst.into(), lpszClassName: windows::core::PCWSTR(cls.as_ptr()), ..Default::default() };
        RegisterClassW(&wc);
        let Ok(_h) = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None) else { return };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() { DispatchMessageW(&msg); }
    });
}

// ---------- задача Планировщика: помощник с правами администратора без запроса при каждом запуске ----------
const TASK: &str = "Bar Alt+Tab";
/// задачу помощника сейчас создают (Windows спрашивает разрешение) — не пытаться запустить её раньше
static CREATING: AtomicBool = AtomicBool::new(false);
/// создать задачу — Windows один раз спросит разрешение (UAC). true — создана
fn create_helper_task() -> bool {
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let params = format!("/Create /TN \"{TASK}\" /TR \"\\\"{exe}\\\" --alttab-helper\" /SC ONCE /ST 00:00 /RL HIGHEST /F");
    let (verb, file, par) = (wide("runas"), wide("schtasks.exe"), wide(&params));
    unsafe {
        let mut i = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: windows::core::PCWSTR(verb.as_ptr()), lpFile: windows::core::PCWSTR(file.as_ptr()), lpParameters: windows::core::PCWSTR(par.as_ptr()),
            nShow: SW_HIDE.0, ..Default::default()
        };
        if ShellExecuteExW(&mut i).is_err() || i.hProcess.is_invalid() { ctx::log("Alt+Tab: в окне Windows отказались дать права администратора"); return false; }
        WaitForSingleObject(i.hProcess, 20_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(i.hProcess, &mut code);
        let _ = windows::Win32::Foundation::CloseHandle(i.hProcess);
        ctx::log(&format!("Alt+Tab: задача помощника {}", if code == 0 { "создана".to_string() } else { format!("не создана (код {code})") }));
        code == 0
    }
}
/// запустить помощника (без запроса: задача уже с повышенными правами)
fn run_helper_task() {
    use std::os::windows::process::CommandExt;
    if helper_hwnd().is_some() { return; }
    let ok = std::process::Command::new("schtasks").args(["/Run", "/TN", TASK]).creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map_or(false, |s| s.success());
    if !ok { ctx::log("Alt+Tab: задачу помощника запустить не удалось (её нет? выключите и включите «Окна администратора»)"); }
}
/// закрыть помощника и дождаться (до 3 с): перед обновлением — он с правами администратора держит Bar.exe,
/// и установщик (с обычными правами) не может ни закрыть его, ни заменить файл
pub fn quit_helper() {
    let Some(h) = helper_hwnd() else { return };
    unsafe { let _ = PostMessageW(Some(h), WM_AT_QUIT, WPARAM(0), LPARAM(0)); }
    for _ in 0..30 { if helper_hwnd().is_none() { return; } std::thread::sleep(Duration::from_millis(100)); }
    ctx::log("Alt+Tab: помощник не закрылся за 3 с");
}
/// окно на переднем плане запущено с правами администратора, а помощника нет — Alt+Tab Bar над ним не сработает.
/// В журнал один раз на программу: так видно, почему у кого-то в игре открывается Alt+Tab Windows
fn note_elevated_foreground() {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let (name, elevated) = crate::guard::foreground();
    if !elevated || name.is_empty() { return; }
    let mut seen = SEEN.lock().unwrap();
    if seen.contains(&name) { return; }
    seen.push(name.clone());
    ctx::log(&format!("Alt+Tab: {name} запущен с правами администратора — над ним работает Alt+Tab Windows (нужна галочка «Окна администратора», окна администратора={})", cfg()["admin"] == true));
}

// ---------- сам помощник (Bar.exe --alttab-helper, с правами администратора) ----------
unsafe extern "system" fn helperproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_AT_ALLOW => { ALLOW.store(wp.0 != 0, Ordering::Relaxed); LRESULT(0) }
        WM_AT_FOCUS => { if lp.0 == 0 { OPEN.store(false, Ordering::Relaxed); } LRESULT(focus_window(wp.0 as i64) as isize) }
        WM_AT_CLOSED => { OPEN.store(false, Ordering::Relaxed); LRESULT(0) }
        WM_AT_QUIT => { PostQuitMessage(0); LRESULT(0) }
        WM_AT_ALTQ => LRESULT(key_down(VK_MENU) as isize),
        _ => DefWindowProcW(h, m, wp, lp),
    }
}
/// ловит Alt+Tab везде (в том числе над окнами администратора) и передаёт основному Bar; закрывается вместе с ним
pub fn helper_main() {
    IS_HELPER.store(true, Ordering::Relaxed);
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cls = wide("BarAltTabHelper");
        let wc = WNDCLASSW { lpfnWndProc: Some(helperproc), hInstance: inst.into(), lpszClassName: windows::core::PCWSTR(cls.as_ptr()), ..Default::default() };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None) else { return };
        // основной Bar — с обычными правами: разрешить его сообщения этому окну
        for m in [WM_AT_ALLOW, WM_AT_FOCUS, WM_AT_QUIT, WM_AT_CLOSED, WM_AT_REHOOK, WM_AT_ALTQ] { let _ = ChangeWindowMessageFilterEx(h, m, MSGFLT_ALLOW, None); }
        hook_thread_priority();
        // приёмник основного Bar — сразу, а не через 250 мс: иначе первые нажатия уходили в никуда
        if let Some(s) = sink_hwnd() { SINK.store(s.0 as isize, Ordering::Relaxed); }
        let mut hook = None;
        rehook(&mut hook);
        let _ = SetTimer(Some(h), 1, 250, None);
        let mut ticks = 0u32;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_AT_REHOOK { if !open_now() { rehook(&mut hook); } continue; }
            if msg.message == WM_TIMER {
                ticks += 1;
                // основной Bar закрылся (выход, обновление) — закрыться тоже, иначе Bar.exe остался бы занят
                match sink_hwnd() { Some(s) => SINK.store(s.0 as isize, Ordering::Relaxed), None => if ticks > 8 { break } }
                // раз в 10 с — перехватчик заново (если Windows его сняла)
                if ticks % 40 == 0 && !open_now() { rehook(&mut hook); }
                continue;
            }
            DispatchMessageW(&msg);
        }
        if let Some(k) = hook { let _ = UnhookWindowsHookEx(k); }
    }
}
