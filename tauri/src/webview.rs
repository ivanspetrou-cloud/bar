// Настройки WebView2 для окон Bar: без браузерного меню и горячих клавиш браузера (как в Electron-версии),
// разрешения страницы — только микрофон (диктофон) и уведомления; пути перетащенных из Проводника файлов
// (страница их не видит — WebView2 отдаёт их только приложению); экономия памяти, пока окно не нужно.
use serde_json::json;
use tauri::WebviewWindow;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{Interface, PWSTR};

/// Параметры движка для всех окон Bar (должны совпадать у всех окон — иначе WebView2 не создаст окно).
/// Chromium сам решает, что окно «закрыто» другими окнами (например, игрой на весь экран на единственном мониторе),
/// и перестаёт его рисовать — анимации входа в игровой режим не отрисовывались, был виден только конец.
/// Отключаем эту слежку и «фоновую» экономию. Первые три — значения Tauri по умолчанию (один --disable-features).
pub const ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows --disable-renderer-backgrounding";
/// значения Tauri по умолчанию — запасной вариант, если движок на этом ПК не принял ARGS (окно нотча не создалось)
pub const DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
pub static USE_ARGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// параметры движка для нового окна (одинаковые у всех окон)
pub fn args() -> &'static str { if USE_ARGS.load(std::sync::atomic::Ordering::Relaxed) { ARGS } else { DEFAULT_ARGS } }

/// У окон Bar нет заголовка Windows вообще. Tauri (tao) оставляет окнам «без рамки» заголовок, меню окна и кнопки
/// «свернуть/развернуть/закрыть» и только прячет их (нулевая рамка в WM_NCCALCSIZE). Но Windows всё равно рисовала
/// заголовок поверх окна: при загрузке, пока её оформление не готово, при зажатии значка в доке (окно захватывает мышь),
/// при смене темы (tao сам перерисовывает заголовок) — и прозрачное окно эту полосу не стирало.
/// Поэтому: 1) заголовка и кнопок нет в стиле окна — рисовать нечего (tao возвращает стиль при своих изменениях окна,
/// WM_STYLECHANGING срезает его и тогда); 2) рамку Windows не рисует на всякий случай; 3) окно сразу перерисовывается.
const FRAME: u32 = 0x00C0_0000 | 0x0008_0000 | 0x0004_0000 | 0x0002_0000 | 0x0001_0000; // WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
const POPUP: u32 = 0x8000_0000;
const CHILD: u32 = 0x4000_0000;
fn frameless(st: u32) -> u32 { if st & CHILD != 0 { st } else { (st & !FRAME) | POPUP } }
unsafe extern "system" fn frame_proc(h: windows::Win32::Foundation::HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM, _id: usize, _data: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{LPARAM, LRESULT};
    match msg {
        0x007C /* WM_STYLECHANGING */ if wp.0 as i32 == -16 /* GWL_STYLE */ && lp.0 != 0 => {
            let s = &mut *(lp.0 as *mut windows::Win32::UI::WindowsAndMessaging::STYLESTRUCT);
            s.styleNew = frameless(s.styleNew);
            windows::Win32::UI::Shell::DefSubclassProc(h, msg, wp, lp)
        }
        0x0085 /* WM_NCPAINT */ | 0x00AE /* WM_NCUAHDRAWCAPTION */ | 0x00AF /* WM_NCUAHDRAWFRAME */ => LRESULT(0),
        // активация: состояние меняется, но заголовок не перерисовывается (lParam = -1)
        0x0086 /* WM_NCACTIVATE */ => windows::Win32::UI::Shell::DefSubclassProc(h, msg, wp, LPARAM(-1)),
        _ => windows::Win32::UI::Shell::DefSubclassProc(h, msg, wp, lp),
    }
}
fn no_frame(w: &WebviewWindow) {
    let Ok(h) = w.hwnd() else { return };
    let h = h.0 as isize;
    // перехват окна ставится только из его потока — потока окон Tauri
    let _ = w.run_on_main_thread(move || unsafe {
        use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE};
        let hw = windows::Win32::Foundation::HWND(h as *mut _);
        use windows::Win32::UI::WindowsAndMessaging::*;
        let _ = windows::Win32::UI::Shell::SetWindowSubclass(hw, Some(frame_proc), 0x42415246, 0);
        let st = GetWindowLongPtrW(hw, GWL_STYLE) as u32;
        if frameless(st) != st {
            SetWindowLongPtrW(hw, GWL_STYLE, frameless(st) as i32 as isize);
            let _ = SetWindowPos(hw, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
        // если заголовок уже успели нарисовать (при создании окна) — стереть
        let _ = RedrawWindow(Some(hw), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN);
    });
}

pub fn attach(w: &WebviewWindow) {
    // «не полноэкранное окно» для Windows: окна Bar во весь монитор (переключатель Alt+Tab, нотч, док) иначе считаются
    // полноэкранной программой — и Windows при каждом их показе и скрытии снова показывает свою панель задач на всех мониторах
    if let Ok(h) = w.hwnd() { unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetPropW(windows::Win32::Foundation::HWND(h.0 as *mut _), windows::core::w!("NonRudeHWND"), Some(windows::Win32::Foundation::HANDLE(1 as *mut _)));
    } }
    no_frame(w);
    let label = w.label().to_string();
    let _ = w.with_webview(move |pw| unsafe {
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        if let Ok(s) = core.Settings() {
            let _ = s.SetAreDefaultContextMenusEnabled(false);
            let _ = s.SetIsStatusBarEnabled(false);
            let _ = s.SetIsZoomControlEnabled(false);
            if let Ok(s3) = s.cast::<ICoreWebView2Settings3>() { let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false); }
            if let Ok(s4) = s.cast::<ICoreWebView2Settings4>() { let _ = s4.SetIsGeneralAutofillEnabled(false); let _ = s4.SetIsPasswordAutosaveEnabled(false); }
            if let Ok(s5) = s.cast::<ICoreWebView2Settings5>() { let _ = s5.SetIsPinchZoomEnabled(false); }
            if let Ok(s6) = s.cast::<ICoreWebView2Settings6>() { let _ = s6.SetIsSwipeNavigationEnabled(false); }
        }
        let mut tok = 0i64;
        let _ = core.add_PermissionRequested(&webview2_com::PermissionRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(a) = args {
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                let _ = a.PermissionKind(&mut kind);
                let ok = kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE || kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS || kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ;
                let _ = a.SetState(if ok { COREWEBVIEW2_PERMISSION_STATE_ALLOW } else { COREWEBVIEW2_PERMISSION_STATE_DENY });
            }
            Ok(())
        })), &mut tok);
        let lab = label.clone();
        let _ = core.add_WebMessageReceived(&webview2_com::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            let Some(a) = args else { return Ok(()) };
            let mut s = PWSTR::null();
            if a.TryGetWebMessageAsString(&mut s).is_err() { return Ok(()) }
            let msg = s.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
            let Some(id) = msg.strip_prefix("bar-drop:") else { return Ok(()) };
            let mut paths = Vec::new();
            if let Ok(a2) = a.cast::<ICoreWebView2WebMessageReceivedEventArgs2>() {
                if let Ok(objs) = a2.AdditionalObjects() {
                    let mut n = 0u32;
                    let _ = objs.Count(&mut n);
                    for i in 0..n {
                        let Ok(o) = objs.GetValueAtIndex(i) else { continue };
                        let Ok(f) = o.cast::<ICoreWebView2File>() else { continue };
                        let mut p = PWSTR::null();
                        if f.Path(&mut p).is_ok() { paths.push(p.to_string().unwrap_or_default()); windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _)); }
                    }
                }
            }
            crate::ctx::emit_to(&lab, "drop-paths", json!({ "id": id.parse::<u64>().unwrap_or(0), "paths": paths }));
            Ok(())
        })), &mut tok);
        // процесс движка упал (обычно — Windows не дала памяти): причину в журнал, упавшую страницу — загрузить заново
        let lab = label.clone();
        let _ = core.add_ProcessFailed(&webview2_com::ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let Some(a) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            let _ = a.ProcessFailedKind(&mut kind);
            page_failed(&lab, kind);
            Ok(())
        })), &mut tok);
    });
}

fn page_failed(label: &str, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if crate::guard::every(&LAST, 60_000) { crate::ctx::log(&format!("страница «{label}» не отвечает")); }
        return;
    }
    // главный процесс движка закрылся — без него все окна Bar пустые: перезапустить Bar
    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED { crate::ctx::log("движок окон закрылся"); crate::revive::engine_exited(); return; }
    if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
        // вспомогательные процессы движок перезапускает сам; о них сообщают все окна сразу — пишем один раз
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if crate::guard::every(&LAST, 2_000) { crate::ctx::log(&format!("движок окон: упал процесс (вид {})", kind.0)); }
        return;
    }
    crate::ctx::log(&format!("страница «{label}» упала — загружаю заново"));
    if label == crate::alttab::LABEL { crate::alttab::reload_page(); return; }
    // снимок экрана: мёртвое окно закрыло бы весь монитор — отменяем
    if label == "overlay" { std::thread::spawn(|| crate::capture::done(serde_json::Value::Null)); return; }
    // падает снова и снова (памяти всё ещё нет) — не чаще раза в 10 с
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wait = if crate::guard::every(&LAST, 10_000) { 500 } else { 10_000 };
    let label = label.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        // новая страница начинает с закрытого состояния — вернуть в него и окно
        if label == "main" { if crate::ctx::ready() { let n = &crate::ctx::sh().notch; if n.mode() == "full" { n.pill(); } } }
        else { crate::taskbar::page_reset(&label); }
        reload(&label);
    });
}
/// загрузить страницу окна заново
pub fn reload(label: &str) {
    use tauri::Manager;
    let Some(w) = crate::ctx::app().get_webview_window(label) else { return };
    let _ = w.with_webview(|pw| unsafe { if let Ok(core) = pw.controller().CoreWebView2() { let _ = core.Reload(); } });
}

/// меньше памяти, пока окно свёрнуто / не нужно (WebView2 сам отдаёт системе кэши страницы)
/// фокус клавиатуры — странице окна (после того как само окно вышло вперёд)
pub fn focus_page(w: &WebviewWindow) {
    let _ = w.with_webview(|pw| unsafe { let _ = pw.controller().MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC); });
}
pub fn low_memory(w: &WebviewWindow, low: bool) {
    let _ = w.with_webview(move |pw| unsafe {
        if let Ok(core) = pw.controller().CoreWebView2() {
            if let Ok(c) = core.cast::<ICoreWebView2_19>() {
                let _ = c.SetMemoryUsageTargetLevel(if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL });
            }
        }
    });
}
