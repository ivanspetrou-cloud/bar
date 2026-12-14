// Оболочка Windows: открыть файл / папку / ссылку, показать в папке, в корзину, сведения о файле, перетащить файл
// из Bar в другую программу, диалоги выбора файла и папки, контекстное меню, автозапуск, места Windows, питание.
use serde_json::{json, Value};
use std::path::Path;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ctx;

pub fn hwnd_of(label: &str) -> HWND {
    use tauri::Manager;
    ctx::app().get_webview_window(label).and_then(|w| w.hwnd().ok()).map(|h| HWND(h.0 as *mut _)).unwrap_or_default()
}
fn exec(file: &str, params: &str) {
    unsafe { ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(file), &HSTRING::from(params), PCWSTR::null(), SW_SHOWNORMAL); }
}
pub fn open_path(p: &str) { if !p.is_empty() { exec(p, ""); } }
pub fn show_in_folder(p: &str) { let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", p)).spawn(); }
pub fn open_url(u: &str) { let l = u.to_lowercase(); if l.starts_with("https://") || l.starts_with("http://") { exec(u, ""); } }
pub fn explorer(arg: &str) { let _ = std::process::Command::new("explorer.exe").arg(arg).spawn(); }

/// в корзину (с возможностью восстановить)
pub fn trash(p: &str) -> bool {
    let w: Vec<u16> = p.encode_utf16().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(w.as_ptr()), fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16, ..Default::default() };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}
pub fn file_info(p: &str) -> Value {
    let Ok(m) = std::fs::metadata(p) else { return json!({ "ok": false }) };
    let icon = ctx::sh().act.call_t("fileicon", p, 6000).ok().and_then(|v| v.as_str().map(|s| format!("data:image/png;base64,{}", s))).filter(|s| s.len() > 40).unwrap_or_default();
    json!({ "ok": true, "size": m.len(), "isDir": m.is_dir(), "icon": icon })
}

// ---------- перетащить файл из Bar в другую программу (как обычное перетаскивание из Проводника) ----------
pub fn start_drag(p: String) {
    if !Path::new(&p).exists() { return; }
    let _ = ctx::app().run_on_main_thread(move || unsafe {
        let _ = windows::Win32::System::Ole::OleInitialize(None);
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p.as_str()), None) else { return };
        let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return };
        let _ = SHDoDragDrop(Some(hwnd_of("main")), &data, None, windows::Win32::System::Ole::DROPEFFECT_COPY | windows::Win32::System::Ole::DROPEFFECT_LINK);
    });
}

// ---------- диалоги выбора: свой поток со своим однопоточным COM ----------
fn pick(folder: bool, title: &str, owner: HWND) -> Option<String> {
    let t = title.to_string();
    let owner = owner.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut o = d.GetOptions().ok()?;
        o |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if folder { o |= FOS_PICKFOLDERS; } else { o |= FOS_FILEMUSTEXIST | FOS_NODEREFERENCELINKS; }
        let _ = d.SetOptions(o);
        let _ = d.SetTitle(&HSTRING::from(t.as_str()));
        if !folder {
            let (n1, s1) = (HSTRING::from("Программы"), HSTRING::from("*.exe;*.lnk;*.bat;*.cmd"));
            let spec = [windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC { pszName: PCWSTR(n1.as_ptr()), pszSpec: PCWSTR(s1.as_ptr()) }];
            let _ = d.SetFileTypes(&spec);
        }
        d.Show(Some(HWND(owner as *mut _))).ok()?;
        let r = d.GetResult().ok()?;
        let p = r.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }).join().ok().flatten()
}
pub fn pick_exe(owner: &str) -> Value { pick(false, "Программа для таскбара", hwnd_of(owner)).map(Value::from).unwrap_or(Value::Null) }
pub fn pick_folder(owner: &str) -> Value { pick(true, "Папка для таскбара", hwnd_of(owner)).map(Value::from).unwrap_or(Value::Null) }

// ---------- контекстное меню у курсора: [{ id, label, enabled, checked, sep }] → id выбранного или null ----------
pub fn popup_menu(owner: &str, items: &Value) -> Value {
    let items = items.as_array().cloned().unwrap_or_default();
    let owner = hwnd_of(owner).0 as isize;
    let (tx, rx) = std::sync::mpsc::channel();
    let its = items.clone();
    let _ = ctx::app().run_on_main_thread(move || unsafe {
        let Ok(m) = CreatePopupMenu() else { let _ = tx.send(0); return };
        for (i, it) in its.iter().enumerate() {
            if it["sep"].as_bool() == Some(true) { let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null()); continue; }
            let mut f = MF_STRING;
            if it["enabled"].as_bool() == Some(false) { f |= MF_GRAYED; }
            if it["checked"].as_bool() == Some(true) { f |= MF_CHECKED; }
            let _ = AppendMenuW(m, f, i + 1, &HSTRING::from(it["label"].as_str().unwrap_or("")));
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let h = HWND(owner as *mut _);
        let _ = SetForegroundWindow(h);
        let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, Some(0), h, None);
        let _ = DestroyMenu(m);
        let _ = tx.send(r.0 as usize);
    });
    match rx.recv() { Ok(n) if n > 0 => items.get(n - 1).map(|it| it["id"].clone()).unwrap_or(Value::Null), _ => Value::Null }
}

// ---------- автозапуск ----------
// Запись в HKCU\…\Run (как у Electron-версии) Windows запускает в общей очереди автозагрузки — после Discord, Steam
// и прочих, иногда через минуту после входа. Поэтому главный путь — задача Планировщика «Bar» на вход этого
// пользователя (без прав администратора, без очереди). Запись Run остаётся запасной (если задачу не дала создать
// политика) и признаком «автозапуск включён». Оба запуска — с ключом --autostart: второй Bar молча выходит.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "app.bar.notch";
const TASK: &str = "Bar";
pub const AUTOSTART_ARG: &str = "--autostart";
fn exe() -> String { std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default() }
pub fn autostart() -> bool {
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut n = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(RUN_NAME), RRF_RT_REG_SZ, None, None, Some(&mut n)).is_ok()
    }
}
pub fn set_autostart(on: bool) {
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut k = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(RUN), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut k, None).is_err() { return; }
        if on {
            let v: Vec<u16> = format!("\"{}\" {AUTOSTART_ARG}", exe()).encode_utf16().chain(Some(0)).collect();
            let b = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            let _ = RegSetValueExW(k, &HSTRING::from(RUN_NAME), None, REG_SZ, Some(b));
        } else { let _ = RegDeleteValueW(k, &HSTRING::from(RUN_NAME)); }
        let _ = RegCloseKey(k);
    }
    std::thread::spawn(move || if on { ensure_task(); } else { schtasks(&["/Delete", "/TN", TASK, "/F"]); });
}
fn schtasks(a: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("schtasks").args(a).creation_flags(0x0800_0000).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map_or(false, |s| s.success())
}
fn xml_esc(s: &str) -> String { s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;") }
/// задача «Bar» на вход пользователя: создать или обновить (путь к Bar.exe). При запуске Bar и при включении автозапуска
pub fn ensure_task() {
    if !autostart() { return; }
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let xml = format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Bar: запуск при входе в Windows</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{u}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{u}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author"><Exec><Command>{e}</Command><Arguments>{AUTOSTART_ARG}</Arguments></Exec></Actions>
</Task>"#, u = xml_esc(&user), e = xml_esc(&exe()));
    let f = std::env::temp_dir().join("bar-autostart-task.xml");
    let mut b: Vec<u8> = vec![0xFF, 0xFE];
    for c in xml.encode_utf16() { b.extend(c.to_le_bytes()); }
    if std::fs::write(&f, b).is_err() { return; }
    let ok = schtasks(&["/Create", "/TN", TASK, "/XML", &f.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&f);
    crate::ctx::log(if ok { "автозапуск: задача Планировщика готова" } else { "автозапуск: задачу создать не удалось — остаётся автозагрузка Windows" });
}

// ---------- диктофон ----------
pub fn save_voice(b64: &str) -> Value {
    let f = ctx::docs_dir("Voice").join(format!("memo-{}.webm", ctx::stamp()));
    if std::fs::write(&f, bar_agent::img::unb64(b64)).is_ok() { json!(f.to_string_lossy()) } else { Value::Null }
}
pub fn list_voice() -> Value {
    let dir = ctx::docs_dir("Voice");
    let mut v: Vec<(u64, Value)> = std::fs::read_dir(&dir).map(|r| r.filter_map(|e| e.ok()).filter_map(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        if !n.ends_with(".webm") { return None; }
        let t = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
        Some((t, json!({ "name": n, "path": e.path().to_string_lossy(), "mtime": t })))
    }).collect()).unwrap_or_default();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    json!(v.into_iter().take(30).map(|x| x.1).collect::<Vec<_>>())
}

/// файл записи для плеера: имя без папок, только .webm из папки Voice; с поддержкой Range (перемотка)
pub fn voice_file(path: &str, range: Option<&str>) -> tauri::http::Response<Vec<u8>> {
    let r = tauri::http::Response::builder().header("Access-Control-Allow-Origin", "*");
    let raw = path.trim_start_matches('/').as_bytes();
    let mut b = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() { if let Ok(x) = u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).unwrap_or(""), 16) { b.push(x); i += 3; continue; } }
        b.push(raw[i]); i += 1;
    }
    let name = String::from_utf8_lossy(&b).to_string();
    let bad = || tauri::http::Response::builder().status(404).body(Vec::new()).unwrap();
    if name.is_empty() || !name.ends_with(".webm") || name.contains(['/', '\\', ':']) || name.contains("..") { return bad(); }
    let Ok(data) = std::fs::read(ctx::docs_dir("Voice").join(&name)) else { return bad() };
    let len = data.len();
    let r = r.header("Content-Type", "audio/webm").header("Accept-Ranges", "bytes");
    if let Some((a, b)) = range.and_then(|h| h.strip_prefix("bytes=")).and_then(|x| x.split_once('-')) {
        let start: usize = a.trim().parse().unwrap_or(0);
        let end: usize = b.trim().parse().ok().filter(|e: &usize| *e < len).unwrap_or(len.saturating_sub(1));
        if start < len && start <= end {
            return r.status(206).header("Content-Range", format!("bytes {start}-{end}/{len}")).body(data[start..=end].to_vec()).unwrap();
        }
    }
    r.status(200).body(data).unwrap()
}

// ---------- запуск программ, места Windows, питание ----------
pub fn app_launch(owner: &str, a: &Value) -> Value {
    if a["admin"] == true { return json!(launch_admin(owner, a)); }
    bar_agent::win::allow_foreground(); // запущенная программа откроется впереди, а не позади (см. win.rs)
    let id = a["id"].as_str().unwrap_or("");
    if !id.is_empty() && !id.starts_with("exe:") { explorer(&format!("shell:AppsFolder\\{}", id)); }
    else if let Some(e) = a["exe"].as_str().filter(|e| !e.is_empty()) { open_path(e); }
    json!(true)
}
/// id программы в «Пуске» (AppsFolder). У открытой программы из Магазина известен только exe, а запускать его
/// напрямую из WindowsApps Windows не даёт — берём её id из списка приложений
fn start_id(a: &Value) -> String {
    let id = a["id"].as_str().unwrap_or("");
    if !id.is_empty() && !id.starts_with("exe:") { return id.to_string(); }
    crate::apps::store_id(a["exe"].as_str().unwrap_or("")).unwrap_or_default()
}
/// выполнить в отдельном потоке с COM: команды оболочки этого требуют
fn in_sta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::spawn(move || unsafe {
        let ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r = f();
        if ok { CoUninitialize(); }
        r
    }).join().ok()
}
/// Можно ли запустить от имени администратора. Обычную программу — да; для остального (Магазин, ярлыки игр и
/// документов) спрашиваем у Windows, есть ли такая команда в её собственном меню: у Калькулятора, например, нет
pub fn can_admin(a: &Value) -> bool {
    let exe = a["exe"].as_str().unwrap_or("").to_lowercase();
    if exe.ends_with("\\explorer.exe") { return false; } // Проводник сам сбрасывает права
    if [".bat", ".cmd", ".msc"].iter().any(|x| exe.ends_with(x)) { return true; } // файлы из поиска
    if exe.ends_with(".exe") && !exe.contains("\\windowsapps\\") { return true; }
    let id = start_id(a);
    if id.is_empty() { return false; }
    in_sta(move || unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(format!("shell:AppsFolder\\{id}")), None).ok()?;
        let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject).ok()?;
        let m = CreatePopupMenu().ok()?;
        let mut found = false;
        if cm.QueryContextMenu(m, 0, 1, 0x7fff, CMF_NORMAL).is_ok() {
            for i in 0..GetMenuItemCount(Some(m)) {
                let n = GetMenuItemID(m, i);
                if n == 0 || n == u32::MAX { continue; }
                let mut b = [0u16; 64];
                if cm.GetCommandString((n - 1) as usize, GCS_VERBW, None, windows::core::PSTR(b.as_mut_ptr() as *mut u8), 63).is_err() { continue; }
                let k = b.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&b[..k]).eq_ignore_ascii_case("runas") { found = true; break; }
            }
        }
        let _ = DestroyMenu(m);
        Some(found)
    }).flatten().unwrap_or(false)
}
/// Запуск от имени администратора: Windows сама спрашивает разрешение. false — отказались или не вышло.
/// Владелец — окно Bar, и оно впереди: иначе запрос Windows открылся бы свёрнутым в панель задач, а она может быть скрыта
fn launch_admin(owner: &str, a: &Value) -> bool {
    let h = hwnd_of(owner).0 as isize;
    let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let (lnk, exe, id) = (s("lnk"), s("exe"), start_id(a));
    let name = if exe.is_empty() { id.clone() } else { Path::new(&exe).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default() };
    let r = in_sta(move || unsafe {
        let h = HWND(h as *mut _);
        let _ = SetForegroundWindow(h);
        let verb = HSTRING::from("runas");
        let mut i = SHELLEXECUTEINFOW { cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOASYNC, hwnd: h, lpVerb: PCWSTR(verb.as_ptr()), nShow: SW_SHOWNORMAL.0, ..Default::default() };
        // ярлык «Пуска» (в нём параметры запуска и рабочая папка) → программа по id → сам exe
        let mut pidl = std::ptr::null_mut();
        let (file, dir);
        if !lnk.is_empty() && Path::new(&lnk).exists() { file = HSTRING::from(&lnk); i.lpFile = PCWSTR(file.as_ptr()); }
        else if !id.is_empty() && SHParseDisplayName(&HSTRING::from(format!("shell:AppsFolder\\{id}")), None, &mut pidl, 0, None).is_ok() { i.fMask |= SEE_MASK_INVOKEIDLIST; i.lpIDList = pidl as *mut _; }
        else {
            file = HSTRING::from(&exe); dir = HSTRING::from(Path::new(&exe).parent().unwrap_or(Path::new("")));
            i.lpFile = PCWSTR(file.as_ptr()); i.lpDirectory = PCWSTR(dir.as_ptr());
        }
        let r = ShellExecuteExW(&mut i);
        if !pidl.is_null() { CoTaskMemFree(Some(pidl as *const _)); }
        r
    });
    match r {
        Some(Ok(())) => true,
        Some(Err(e)) => { ctx::log(&format!("запуск от администратора: {name} — {}", if e.code().0 as u32 == 0x8007_04C7 { "в окне Windows отказались".to_string() } else { e.to_string() })); false }
        None => false,
    }
}
pub fn place(x: &Value) {
    match x["place"].as_str().unwrap_or("") {
        "recycle" => explorer("shell:RecycleBinFolder"), "downloads" => explorer("shell:Downloads"),
        "documents" => explorer("shell:Personal"), "pc" => explorer("shell:MyComputerFolder"),
        "settings" => exec("ms-settings:", ""), "taskmgr" => { let _ = std::process::Command::new("taskmgr.exe").spawn(); }
        _ => if let Some(p) = x["path"].as_str() { if Path::new(p).is_dir() { open_path(p); } },
    }
}
pub fn power(what: &str) {
    use std::os::windows::process::CommandExt;
    let a: &[&str] = match what { "shutdown" => &["/s", "/t", "0"], "restart" => &["/r", "/t", "0"], _ => return };
    let _ = std::process::Command::new("shutdown.exe").args(a).creation_flags(0x0800_0000).spawn();
}
pub fn lock() { unsafe { let _ = windows::Win32::System::Shutdown::LockWorkStation(); } }
