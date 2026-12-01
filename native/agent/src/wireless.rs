// Заряд там, где Windows его не знает (дополняет sys::bt):
//  • эфир Bluetooth LE — AirPods/Beats (данные Apple 0x004C, «proximity pairing») и наушники Google Fast Pair (служба 0xFE2C):
//    левый, правый, кейс. Только слушаем (пассивно), к устройствам не подключаемся, ничего не передаём;
//  • прямое чтение стандартной службы заряда Bluetooth LE (0x180F / 0x2A19) — только чтение;
//  • геймпады: Xbox (Windows.Gaming.Input), DualSense и DualShock 4 (входной отчёт HID, только чтение).
// Форматы — по открытым описаниям (OpenPods/LibrePods, спецификация Google Fast Pair, драйвер hid-sony/hid-playstation Linux).
// Всё остаётся на этом ПК.
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::Advertisement::*;
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothLEDevice};
use windows::Devices::Bluetooth::GenericAttributeProfile::{GattCharacteristicUuids, GattCommunicationStatus, GattServiceUuids};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, IBuffer};

fn bytes(b: &IBuffer) -> Vec<u8> {
    let n = b.Length().unwrap_or(0) as usize;
    let mut v = vec![0u8; n];
    if n > 0 { if let Ok(r) = DataReader::FromBuffer(b) { let _ = r.ReadBytes(&mut v); } }
    v
}

// ---------- эфир BLE ----------
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Src { Apple, FastPair }
#[derive(Clone, Debug)]
pub struct Buds { pub src: Src, pub model: u16, pub l: i32, pub r: i32, pub c: i32, pub lc: bool, pub rc: bool, pub cc: bool, pub rssi: i16, pub at: Instant }

struct Air { watcher: Option<BluetoothLEAdvertisementWatcher>, seen: HashMap<u64, Buds>, last_need: Instant }
static AIR: Mutex<Option<Air>> = Mutex::new(None);

/// AirPods/Beats: данные производителя Apple, тип 0x07, 25 байт после длины.
/// [2..4] модель, [4] состояние (бит 0x20 — какой наушник «основной»), [5] уровни двух наушников (полубайты, 0–10 → ×10%, 15 — нет),
/// [6] старший полубайт — зарядка (1 — один, 2 — другой, 4 — кейс), младший — кейс.
pub fn parse_apple(d: &[u8]) -> Option<(u16, [i32; 3], [bool; 3])> {
    if d.len() < 9 || d[0] != 0x07 || d[1] < 0x19 { return None; }
    let model = u16::from_be_bytes([d[3], d[4]]);
    let st = d[5];
    let flip = st & 0x20 == 0;
    let (hi, lo) = ((d[6] >> 4) as i32, (d[6] & 0x0F) as i32);
    let (l, r) = if flip { (hi, lo) } else { (lo, hi) };
    let chg = d[7] >> 4;
    let c = (d[7] & 0x0F) as i32;
    let lvl = |x: i32| if x <= 10 { x * 10 } else { -1 };
    let (lc, rc) = if flip { (chg & 0x02 != 0, chg & 0x01 != 0) } else { (chg & 0x01 != 0, chg & 0x02 != 0) };
    Some((model, [lvl(l), lvl(r), lvl(c)], [lc, rc, chg & 0x04 != 0]))
}
/// Google Fast Pair (данные службы 0xFE2C, когда устройство не в режиме сопряжения): байт версии, дальше поля «длина<<4 | тип»;
/// тип 3/4 — заряд: по байту на левый, правый, кейс (бит 7 — заряжается, 0–100, 0x7F — неизвестно).
pub fn parse_fast_pair(d: &[u8]) -> Option<([i32; 3], [bool; 3])> {
    if d.len() < 4 || d[0] & 0xE0 != 0 { return None; }
    let mut i = 1;
    while i < d.len() {
        let (len, ty) = ((d[i] >> 4) as usize, d[i] & 0x0F);
        let body = d.get(i + 1..i + 1 + len)?;
        if ty == 3 || ty == 4 {
            let mut lv = [-1; 3]; let mut ch = [false; 3];
            for (k, b) in body.iter().take(3).enumerate() { let v = (b & 0x7F) as i32; if v <= 100 { lv[k] = v; ch[k] = b & 0x80 != 0; } }
            return Some((lv, ch));
        }
        i += 1 + len;
    }
    None
}

static HEARD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn on_adv(a: &BluetoothLEAdvertisementReceivedEventArgs) -> windows::core::Result<()> {
    HEARD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rssi = a.RawSignalStrengthInDBm()?;
    let addr = a.BluetoothAddress()?;
    let adv = a.Advertisement()?;
    let mut got: Option<Buds> = None;
    for m in adv.ManufacturerData()? {
        if m.CompanyId()? != 0x004C { continue; }
        if let Some((model, lv, ch)) = parse_apple(&bytes(&m.Data()?)) {
            got = Some(Buds { src: Src::Apple, model, l: lv[0], r: lv[1], c: lv[2], lc: ch[0], rc: ch[1], cc: ch[2], rssi, at: Instant::now() });
        }
    }
    if got.is_none() {
        for s in adv.DataSections()? {
            if s.DataType()? != 0x16 { continue; } // данные службы, 16-битный UUID
            let d = bytes(&s.Data()?);
            if d.len() < 3 || d[0] != 0x2C || d[1] != 0xFE { continue; }
            if let Some((lv, ch)) = parse_fast_pair(&d[2..]) {
                got = Some(Buds { src: Src::FastPair, model: 0, l: lv[0], r: lv[1], c: lv[2], lc: ch[0], rc: ch[1], cc: ch[2], rssi, at: Instant::now() });
            }
        }
    }
    if let Some(b) = got {
        if let Some(air) = AIR.lock().unwrap().as_mut() { air.seen.insert(addr, b); }
    }
    Ok(())
}

/// слушать эфир, пока нужно (наушники на связи); выключается сам через 10 минут без надобности
/// true — только что начали слушать
fn air_need(on: bool) -> bool {
    let mut started = false;
    let mut g = AIR.lock().unwrap();
    let air = g.get_or_insert_with(|| Air { watcher: None, seen: HashMap::new(), last_need: Instant::now() });
    if on { air.last_need = Instant::now(); }
    let want = air.last_need.elapsed() < Duration::from_secs(600);
    if want && air.watcher.is_none() {
        let w = (|| -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
            let w = BluetoothLEAdvertisementWatcher::new()?;
            w.SetScanningMode(BluetoothLEScanningMode::Passive)?;
            w.Received(&TypedEventHandler::new(|_, a: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| { if let Some(a) = a.as_ref() { let _ = on_adv(a); } Ok(()) }))?;
            w.Start()?;
            Ok(w)
        })();
        if let Ok(w) = w { air.watcher = Some(w); started = true; }
    } else if !want {
        if let Some(w) = air.watcher.take() { let _ = w.Stop(); }
        air.seen.clear();
    }
    air.seen.retain(|_, b| b.at.elapsed() < Duration::from_secs(120));
    started
}
/// самый сильный сигнал нужного вида за последнюю минуту, не слабее −75 дБм (свои наушники рядом, чужие — дальше)
fn best(src: Src) -> Option<Buds> {
    let g = AIR.lock().unwrap();
    g.as_ref()?.seen.values().filter(|b| b.src == src && b.at.elapsed() < Duration::from_secs(60) && b.rssi >= -75 && (b.l >= 0 || b.r >= 0))
        .max_by_key(|b| b.rssi).cloned()
}
pub fn air_diag() -> Vec<String> {
    let g = AIR.lock().unwrap();
    let Some(a) = g.as_ref() else { return vec!["эфир BLE: не слушается".into()] };
    let st = a.watcher.as_ref().and_then(|w| w.Status().ok()).map_or(-1, |s| s.0);
    let mut l = vec![format!("эфир BLE: {} (состояние {st}), услышано объявлений: {}", if a.watcher.is_some() { "слушается" } else { "выключен" }, HEARD.load(std::sync::atomic::Ordering::Relaxed))];
    for b in a.seen.values() { l.push(format!("  {:?} модель {:04X} L {} R {} кейс {} ({} дБм, {} с назад)", b.src, b.model, b.l, b.r, b.c, b.rssi, b.at.elapsed().as_secs())); }
    l
}

fn apple_name(n: &str) -> bool { let n = n.to_lowercase(); n.contains("airpods") || n.contains("beats") || n.contains("powerbeats") }

// ---------- прямое чтение заряда BLE (0x180F/0x2A19) ----------
fn gatt_battery(addr: u64) -> Option<i64> {
    // асинхронные вызовы WinRT без тайм-аута — в отдельном потоке, ждём не дольше 6 с
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = (|| -> windows::core::Result<Option<i64>> {
            let dev = BluetoothLEDevice::FromBluetoothAddressAsync(addr)?.join()?;
            for mode in [BluetoothCacheMode::Uncached, BluetoothCacheMode::Cached] {
                let sr = dev.GetGattServicesForUuidWithCacheModeAsync(GattServiceUuids::Battery()?, mode)?.join()?;
                if sr.Status()? != GattCommunicationStatus::Success { continue; }
                for s in sr.Services()? {
                    let cr = s.GetCharacteristicsForUuidWithCacheModeAsync(GattCharacteristicUuids::BatteryLevel()?, mode)?.join()?;
                    if cr.Status()? != GattCommunicationStatus::Success { continue; }
                    for c in cr.Characteristics()? {
                        let v = c.ReadValueWithCacheModeAsync(mode)?.join()?;
                        if v.Status()? != GattCommunicationStatus::Success { continue; }
                        if let Some(&b) = bytes(&v.Value()?).first() { if b <= 100 { return Ok(Some(b as i64)); } }
                    }
                }
            }
            Ok(None)
        })();
        let _ = tx.send(r.ok().flatten());
    });
    rx.recv_timeout(Duration::from_secs(6)).ok().flatten()
}

// ---------- геймпады ----------
pub struct Pad { pub name: String, pub level: i64, pub charging: bool, pub bt: bool, pub vendor: u16 }

fn sony() -> Vec<Pad> {
    use crate::hid::raw;
    let mut out = Vec::new();
    for p in raw::paths("054c") {
        let lp = p.to_lowercase();
        let Some((_, pid)) = raw::vid_pid(&lp) else { continue };
        let (name, edge) = match pid.as_str() { "0ce6" => ("DualSense", false), "0df2" => ("DualSense Edge", false), "05c4" | "09cc" | "0ba0" => ("DualShock 4", true), _ => continue };
        let ds4 = edge; // для DualShock 4 — свой формат
        let Some((c, _)) = raw::caps(&p) else { continue };
        if c.page != 0x01 || c.usage != 0x05 { continue; }
        let bt = lp.contains("00001124-0000-1000-8000-00805f9b34fb") || lp.contains("_vid&0002054c");
        let Some(h) = raw::open_read(&p) else { continue };
        let len = c.inp.max(64) as usize;
        let mut rep = raw::read_report(&h, len, 300);
        // по Bluetooth геймпад сначала шлёт урезанный отчёт без заряда; полный включается чтением калибровки (feature 0x05 / 0x02)
        if bt && rep.as_ref().map_or(true, |r| r.first() == Some(&0x01)) {
            let mut f = vec![0u8; if ds4 { 37 } else { 41 }]; f[0] = if ds4 { 0x02 } else { 0x05 };
            raw::get_feature(&h, &mut f);
            for _ in 0..4 { rep = raw::read_report(&h, len, 300); if rep.as_ref().map_or(false, |r| r.first() != Some(&0x01)) { break; } }
        }
        let Some(r) = rep else { continue };
        let (lvl, chg) = if ds4 {
            let off = match r.first() { Some(0x01) if !bt => 30, Some(0x11) => 32, _ => continue };
            let Some(&b) = r.get(off) else { continue };
            let cable = b & 0x10 != 0;
            let mut cap = (b & 0x0F) as i64;
            let chg = cable && cap <= 10;
            if !cable { cap += 1; }
            ((cap.min(10)) * 10, chg)
        } else {
            let off = match r.first() { Some(0x01) if !bt => 53, Some(0x31) => 54, _ => continue };
            let Some(&b) = r.get(off) else { continue };
            let (lv, st) = ((b & 0x0F) as i64, b >> 4);
            match st { 0 => ((lv * 10 + 5).min(100), false), 1 => ((lv * 10 + 5).min(100), true), 2 => (100, false), _ => continue }
        };
        out.push(Pad { name: name.into(), level: lvl, charging: chg, bt, vendor: 0x054C });
    }
    out
}

fn wgi() -> Vec<Pad> {
    use windows::Gaming::Input::RawGameController;
    let mut out = Vec::new();
    let Ok(list) = RawGameController::RawGameControllers() else { return out };
    for c in list {
        let Ok(rep) = c.TryGetBatteryReport() else { continue };
        let (Some(rem), Some(full)) = (rep.RemainingCapacityInMilliwattHours().ok().and_then(|v| v.Value().ok()), rep.FullChargeCapacityInMilliwattHours().ok().and_then(|v| v.Value().ok())) else { continue };
        if full <= 0 { continue; }
        let vendor = c.HardwareVendorId().unwrap_or(0);
        if vendor == 0x054C { continue; } // Sony читаем сами
        let st = rep.Status().map(|s| s.0).unwrap_or(0); // 0 нет батареи, 1 разряжается, 2 простаивает, 3 заряжается
        if st == 0 { continue; }
        let name = c.DisplayName().map(|s| s.to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "Геймпад".into());
        let wireless = c.IsWireless().unwrap_or(true);
        out.push(Pad { name, level: ((rem as f64 / full as f64) * 100.0).round().clamp(0.0, 100.0) as i64, charging: st == 3, bt: wireless, vendor });
    }
    out
}
pub fn pads() -> Vec<Pad> { let mut v = sony(); v.extend(wgi()); v }

// ---------- всё вместе: дополнить список Bluetooth ----------
static GATT_AT: Mutex<Option<HashMap<u64, (Instant, Option<i64>)>>> = Mutex::new(None);

/// `list` — устройства из sys::bt (объекты name/level/connected/charging/kind), `addr` — адрес каждого и BLE ли он
pub fn enrich(list: &mut Vec<Map<String, Value>>, addr: &[(u64, bool)]) {
    // 1. наушники: AirPods/Beats всегда из эфира (там левый, правый и кейс); остальные без заряда — Fast Pair
    let need_air = list.iter().any(|d| d["connected"].as_bool() == Some(true) && (apple_name(d["name"].as_str().unwrap_or("")) || (d["kind"] == "headphones" && d["level"].as_i64().unwrap_or(-1) < 0)));
    // наушники шлют объявления несколько раз в секунду: только что начали слушать — подождать их, а не ждать следующего опроса
    if air_need(need_air) { std::thread::sleep(Duration::from_secs(3)); }
    for d in list.iter_mut() {
        if d["connected"].as_bool() != Some(true) { continue; }
        let name = d["name"].as_str().unwrap_or("").to_string();
        let b = if apple_name(&name) { best(Src::Apple) } else if d["kind"] == "headphones" && d["level"].as_i64().unwrap_or(-1) < 0 { best(Src::FastPair) } else { None };
        if let Some(b) = b {
            let buds: Vec<i32> = [b.l, b.r].into_iter().filter(|x| *x >= 0).collect();
            if let Some(&m) = buds.iter().min() {
                d.insert("level".into(), json!(m));
                d.insert("charging".into(), json!((b.l < 0 || b.lc) && (b.r < 0 || b.rc)));
                d.insert("parts".into(), json!({ "l": b.l, "r": b.r, "c": b.c, "lc": b.lc, "rc": b.rc, "cc": b.cc }));
                if d["kind"].as_str().map_or(true, |k| k.is_empty()) { d.insert("kind".into(), json!("headphones")); }
            }
        }
    }
    // 2. BLE-устройства на связи, для которых Windows не знает заряд: читаем сами (не чаще раза в 10 минут на устройство)
    {
        let mut g = GATT_AT.lock().unwrap();
        let cache = g.get_or_insert_with(HashMap::new);
        for (d, &(a, le)) in list.iter_mut().zip(addr) {
            if !le || a == 0 || d["connected"].as_bool() != Some(true) || d["level"].as_i64().unwrap_or(-1) >= 0 { continue; }
            let fresh = cache.get(&a).filter(|(t, _)| t.elapsed() < Duration::from_secs(600)).map(|x| x.1);
            let v = match fresh { Some(v) => v, None => { let v = gatt_battery(a); cache.insert(a, (Instant::now(), v)); v } };
            if let Some(v) = v { d.insert("level".into(), json!(v)); }
        }
    }
    // 3. геймпады: беспроводной — заряд к его строке Bluetooth (у Sony она «Wireless Controller»), остальные — отдельной строкой
    for p in pads() {
        let hit = if p.bt { list.iter_mut().find(|d| {
            let n = d["name"].as_str().unwrap_or("").to_lowercase();
            d["connected"].as_bool() == Some(true) && d["level"].as_i64().unwrap_or(-1) < 0 && !d.contains_key("pad")
                && (if p.vendor == 0x054C { n.contains("wireless controller") || n.contains("dualsense") || n.contains("dualshock") } else if p.vendor == 0x045E { n.contains("xbox") } else { d["kind"] == "gamepad" })
        }) } else { None };
        match hit {
            Some(d) => { d.insert("level".into(), json!(p.level)); d.insert("charging".into(), json!(p.charging)); d.insert("kind".into(), json!("gamepad")); d.insert("pad".into(), json!(true)); if p.vendor == 0x054C { d.insert("name".into(), json!(p.name)); } }
            None => {
                let mut o = Map::new();
                o.insert("name".into(), json!(p.name)); o.insert("level".into(), json!(p.level)); o.insert("connected".into(), json!(true));
                o.insert("charging".into(), json!(p.charging)); o.insert("kind".into(), json!("gamepad")); o.insert("pad".into(), json!(true));
                list.push(o);
            }
        }
    }
    for d in list.iter_mut() { d.remove("pad"); }
}

pub fn diag() -> Vec<String> {
    let mut l = air_diag();
    for p in pads() { l.push(format!("геймпад: {} {}%{} ({}, {:04X})", p.name, p.level, if p.charging { " заряжается" } else { "" }, if p.bt { "без провода" } else { "провод" }, p.vendor)); }
    l
}

#[cfg(test)]
mod t {
    use super::*;
    #[test]
    fn apple() {
        // AirPods Pro: левый 80%, правый 90%, кейс 50%, кейс заряжается; «основной» — левый (бит 0x20 выставлен)
        let d = [0x07, 0x19, 0x01, 0x0E, 0x20, 0x2B, 0x98, 0x45, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let (m, lv, ch) = parse_apple(&d).unwrap();
        assert_eq!(m, 0x0E20);
        assert_eq!(lv, [80, 90, 50]);
        assert_eq!(ch, [false, false, true]);
        let mut f = d; f[5] = 0x0B; // наоборот
        assert_eq!(parse_apple(&f).unwrap().1, [90, 80, 50]);
        let mut u = d; u[6] = 0xF9; assert_eq!(parse_apple(&u).unwrap().1, [90, -1, 50]);
    }
    #[test]
    fn fast_pair() {
        // версия 0; фильтр ключей (длина 4, тип 0); соль (1, тип 1); заряд (3, тип 3): 85%, 90% заряжается, кейс неизвестно
        let d = [0x00, 0x40, 1, 2, 3, 4, 0x11, 0xAA, 0x33, 85, 0x80 | 90, 0x7F];
        let (lv, ch) = parse_fast_pair(&d).unwrap();
        assert_eq!(lv, [85, 90, -1]);
        assert_eq!(ch, [false, true, false]);
        assert!(parse_fast_pair(&[0x00, 0x40, 1, 2, 3, 4]).is_none());
    }
}

#[cfg(test)]
mod live {
    // ручная проверка на этом ПК: cargo test --release --offline --lib live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
        let _ = super::air_need(true);
        std::thread::sleep(std::time::Duration::from_secs(15));
        for l in super::diag() { println!("{l}"); }
    }
}
