//! Connection, Wi-Fi networks, Bluetooth.
use crate::Post;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Devices::Bluetooth::*;
use windows::Devices::Enumeration::*;
use windows::Devices::Radios::*;
use windows::Networking::Connectivity::*;
use windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Com::*;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Wifi {
    pub ssid: String,
    /// 0–100.
    pub signal: u32,
    pub secure: bool,
    pub personal: bool,
    pub known: bool,
    pub connected: bool,
    /// What Windows calls it; not always the name of the network.
    pub profile: String,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bluetooth {
    pub id: String,
    pub le_id: Option<String>,
    /// Uppercase 12-hex Bluetooth MAC address parsed from the device ID.
    pub addr: String,
    pub name: String,
    pub connected: bool,
    pub battery: Option<u8>,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Net {
    /// Power requests share one FIFO worker. Older snapshots predate the latest click.
    pub power_revision: u64,
    pub online: bool,
    pub flight: bool,
    /// Name of the connection; the network's name on Wi-Fi.
    pub name: String,
    pub wireless: bool,
    /// 0–4.
    pub bars: u8,
    /// `None`: this computer has no such radio.
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub networks: Vec<Wifi>,
    pub scanning: bool,
    /// Windows wants the location permission before it lists networks.
    pub blocked: bool,
    /// The network that could not be joined last time.
    pub failed: Option<String>,
    pub wifi_busy: Option<String>,
    pub forget_failed: Option<String>,
    pub save_failed: Option<String>,
    pub devices: Vec<Bluetooth>,
    /// Paired Bluetooth device ID currently connecting or disconnecting.
    pub bt_busy: Option<String>,
    /// Paired Bluetooth device ID whose last connect/disconnect attempt failed.
    pub bt_failed: Option<String>,
}
#[derive(Clone, Debug)]
pub enum Cmd {
    Refresh,
    /// Look around for Wi-Fi networks.
    Scan,
    Scanned(Instant, bool),
    /// List paired Bluetooth devices.
    Devices,
    WatchBatteries(bool),
    BatteryChanged,
    WifiPower(bool, u64),
    BluetoothPower(bool, u64),
    ApplyBluetooth(u64),
    BluetoothToggle(Bluetooth, bool),
    BluetoothDone(String, bool, bool),
    CheckBt(String, bool, u8),
    Connect(String, Option<String>),
    Forget(String, String),
    /// SSID, remaining checks and the destination name for a successful temporary profile.
    Check(String, u8, Option<String>),
    Disconnect,
}

impl Net {
    fn update_networks(&mut self, mut rows: Vec<Wifi>, complete: bool) {
        self.blocked = false;
        // During association Windows can return just the selected SSID, even on a scan callback.
        if !complete || self.wifi_busy.is_some() {
            let joined = rows.iter().any(|w| w.connected);
            for mut old in self.networks.drain(..) {
                if !rows.iter().any(|w| w.ssid == old.ssid) {
                    old.connected &= !joined;
                    rows.push(old);
                }
            }
        }
        self.networks = rows;
    }

    pub fn set_wifi(&mut self, tx: &Sender<Cmd>, on: bool) -> bool {
        let revision = self.power_revision + 1;
        if tx.send(Cmd::WifiPower(on, revision)).is_err() {
            return false;
        }
        self.power_revision = revision;
        self.wifi = Some(on);
        true
    }

    pub fn set_bluetooth(&mut self, tx: &Sender<Cmd>, on: bool) -> bool {
        let revision = self.power_revision + 1;
        if tx.send(Cmd::BluetoothPower(on, revision)).is_err() {
            return false;
        }
        self.power_revision = revision;
        self.bluetooth = Some(on);
        if !on {
            self.bt_busy = None;
            self.bt_failed = None;
        }
        true
    }
}

fn radios() -> Result<[Option<Radio>; 2]> {
    let mut pair = [None, None];
    for r in Radio::GetRadiosAsync()?.join()? {
        let index = match r.Kind() {
            Ok(RadioKind::WiFi) => 0,
            Ok(RadioKind::Bluetooth) => 1,
            _ => continue,
        };
        if pair[index].is_none() {
            pair[index] = Some(r);
        }
    }
    Ok(pair)
}

fn enabled(r: &Option<Radio>) -> Option<bool> {
    r.as_ref()?.State().ok().map(|s| s == RadioState::On)
}

fn power(radio: &Option<Radio>, on: bool) {
    let Some(r) = radio else { return };
    if enabled(radio) == Some(on) {
        return;
    }
    if Radio::RequestAccessAsync().and_then(|a| a.join()) == Ok(RadioAccessStatus::Allowed) {
        let _ = r.SetStateAsync(if on { RadioState::On } else { RadioState::Off }).and_then(|a| a.join());
    }
}

fn take_bluetooth_request(pending: &mut Option<(u64, bool)>, revision: u64) -> Option<bool> {
    pending.take_if(|(id, _)| *id == revision).map(|(_, on)| on)
}

fn status(n: &mut Net) {
    (n.online, n.name, n.wireless, n.bars) = (false, String::new(), false, 0);
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return };
    n.online = p.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::InternetAccess);
    n.wireless = p.IsWlanConnectionProfile().unwrap_or(false);
    n.name = p.ProfileName().map(|s| s.to_string()).unwrap_or_default();
    n.bars = p.GetSignalBars().and_then(|b| b.Value()).unwrap_or(4).min(4);
}

struct Entry {
    wifi: Wifi,
    auth: DOT11_AUTH_ALGORITHM,
    cipher: DOT11_CIPHER_ALGORITHM,
}
struct Wlan {
    handle: HANDLE,
    interface: GUID,
}
impl Wlan {
    fn open() -> Option<Wlan> {
        unsafe {
            let (mut v, mut h) = (0, HANDLE::default());
            if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
                return None;
            }
            let mut l = std::ptr::null_mut();
            let mut w = Wlan { handle: h, interface: GUID::zeroed() };
            if WlanEnumInterfaces(h, None, &mut l) != 0 || l.is_null() {
                return None;
            }
            let ifaces = std::slice::from_raw_parts((*l).InterfaceInfo.as_ptr(), (*l).dwNumberOfItems as usize);
            let picked = ifaces
                .iter()
                .find(|i| i.isState == wlan_interface_state_connected)
                .or_else(|| ifaces.iter().find(|i| i.isState != wlan_interface_state_not_ready))
                .or_else(|| ifaces.first())
                .map(|i| i.InterfaceGuid);
            WlanFreeMemory(l as _);
            picked.map(|interface| {
                w.interface = interface;
                w
            })
        }
    }
    fn entries(&self) -> std::result::Result<Vec<Entry>, u32> {
        unsafe {
            let mut l = std::ptr::null_mut();
            let r = WlanGetAvailableNetworkList(self.handle, &self.interface, 0, None, &mut l);
            if r != 0 || l.is_null() {
                return Err(r);
            }
            let mut out: Vec<Entry> = vec![];
            for n in std::slice::from_raw_parts((*l).Network.as_ptr(), (*l).dwNumberOfItems as usize) {
                let s = &n.dot11Ssid;
                let ssid = String::from_utf8_lossy(&s.ucSSID[..(s.uSSIDLength as usize).min(32)]).into_owned();
                if ssid.is_empty() {
                    continue;
                }
                let w = Wifi {
                    ssid,
                    signal: n.wlanSignalQuality,
                    secure: n.bSecurityEnabled.as_bool(),
                    personal: matches!(n.dot11DefaultAuthAlgorithm, DOT11_AUTH_ALGO_WPA_PSK | DOT11_AUTH_ALGO_RSNA_PSK | DOT11_AUTH_ALGO_WPA3_SAE),
                    known: n.dwFlags & 2 != 0,
                    connected: n.dwFlags & 1 != 0,
                    profile: crate::util::text(&n.strProfileName),
                };
                match out.iter_mut().find(|o| o.wifi.ssid == w.ssid) {
                    Some(o) => {
                        if (!o.wifi.secure && w.secure) || (w.secure == o.wifi.secure && w.signal > o.wifi.signal) {
                            o.wifi.personal = w.personal;
                            o.auth = n.dot11DefaultAuthAlgorithm;
                            o.cipher = n.dot11DefaultCipherAlgorithm;
                        }
                        o.wifi.signal = o.wifi.signal.max(w.signal);
                        o.wifi.known |= w.known;
                        // Two different ones can have the same name. Better to ask for a password in vain.
                        o.wifi.secure |= w.secure;
                        if o.wifi.profile.is_empty() {
                            o.wifi.profile = w.profile;
                        }
                        o.wifi.connected |= w.connected;
                    }
                    None => out.push(Entry { wifi: w, auth: n.dot11DefaultAuthAlgorithm, cipher: n.dot11DefaultCipherAlgorithm }),
                }
            }
            WlanFreeMemory(l as _);
            out.sort_by_key(|e| (!e.wifi.connected, !e.wifi.known, std::cmp::Reverse(e.wifi.signal)));
            Ok(out)
        }
    }
    fn read(&self, net: &mut Net, complete: bool) {
        match self.list() {
            Ok(l) => net.update_networks(l, complete),
            Err(e) => net.blocked = e == ERROR_ACCESS_DENIED.0,
        }
    }
    fn list(&self) -> std::result::Result<Vec<Wifi>, u32> {
        self.entries().map(|v| v.into_iter().map(|e| e.wifi).collect())
    }
    // Try entered credentials as a temporary profile. Only save after Windows confirms the connection.
    fn connect(&self, ssid: &str, password: Option<&str>) -> Option<Option<String>> {
        let entries = self.entries().ok()?;
        let e = entries.iter().find(|e| e.wifi.ssid == ssid)?;
        let (mode, value, save_as) = match password {
            Some(p) => {
                if !e.wifi.personal || (e.wifi.known && e.wifi.profile.is_empty()) {
                    return None;
                }
                let profile = if e.wifi.known { e.wifi.profile.as_str() } else { ssid };
                let xml = profile_xml(profile, ssid, p, e.auth, e.cipher)?;
                (wlan_connection_mode_temporary_profile, xml, Some(profile.to_owned()))
            }
            None if e.wifi.known => (wlan_connection_mode_profile, e.wifi.profile.clone(), None),
            None if !e.wifi.secure => {
                let xml = profile_for(ssid, "", e.auth, e.cipher)?;
                let mut why = 0;
                if unsafe { WlanSetProfile(self.handle, &self.interface, 0, &HSTRING::from(xml), None, false, None, &mut why) } != 0 {
                    return None;
                }
                (wlan_connection_mode_profile, ssid.to_owned(), None)
            }
            None => return None,
        };
        let name = HSTRING::from(value);
        let c = WLAN_CONNECTION_PARAMETERS { wlanConnectionMode: mode, strProfile: PCWSTR(name.as_ptr()), dot11BssType: dot11_BSS_type_any, ..Default::default() };
        (unsafe { WlanConnect(self.handle, &self.interface, &c, None) } == 0).then_some(save_as)
    }

    fn temporary_connection(&self, ssid: &str) -> bool {
        unsafe {
            let mut size = 0;
            let mut ptr = std::ptr::null_mut();
            if WlanQueryInterface(self.handle, &self.interface, wlan_intf_opcode_current_connection, None, &mut size, &mut ptr, None) != 0 || ptr.is_null() {
                return false;
            }
            let matches = if size as usize >= size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                let c = &*ptr.cast::<WLAN_CONNECTION_ATTRIBUTES>();
                let id = &c.wlanAssociationAttributes.dot11Ssid;
                c.isState == wlan_interface_state_connected && c.wlanConnectionMode == wlan_connection_mode_temporary_profile
                    && id.ucSSID.get(..id.uSSIDLength as usize) == Some(ssid.as_bytes())
            } else {
                false
            };
            WlanFreeMemory(ptr);
            matches
        }
    }

    fn forget(&self, profile: &str) -> bool {
        unsafe { WlanDeleteProfile(self.handle, &self.interface, &HSTRING::from(profile), None) == 0 }
    }
}
impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.handle, None);
        }
    }
}

// WlanScan returns before Windows has a new list. Keep the handle until the
// answer, without holding up requests to join a network or switch Wi-Fi off.
struct Scan {
    // Dropped first: WlanCloseHandle waits for callbacks using `notice`.
    wlan: Wlan,
    notice: Arc<Notice>,
}
struct Notice {
    interface: GUID,
    until: Instant,
    tx: Sender<Cmd>,
}
unsafe extern "system" fn scanned(data: *mut L2_NOTIFICATION_DATA, context: *mut std::ffi::c_void) {
    let (Some(d), Some(n)) = (unsafe { data.as_ref() }, unsafe { context.cast::<Notice>().as_ref() }) else { return };
    if d.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM || d.InterfaceGuid != n.interface {
        return;
    }
    let code = WLAN_NOTIFICATION_ACM(d.NotificationCode as i32);
    if code == wlan_notification_acm_scan_complete || code == wlan_notification_acm_scan_fail {
        let _ = n.tx.send(Cmd::Scanned(n.until, code == wlan_notification_acm_scan_complete));
    }
}
impl Scan {
    fn start(wlan: Wlan, tx: Sender<Cmd>) -> Option<Self> {
        let notice = Arc::new(Notice { interface: wlan.interface, until: Instant::now() + Duration::from_secs(4), tx });
        let scan = Self { wlan, notice };
        let w = &scan.wlan;
        unsafe {
            // If notifications are unavailable the deadline still gives us one fresh read.
            WlanRegisterNotification(w.handle, WLAN_NOTIFICATION_SOURCE_ACM, false, Some(scanned), Some(Arc::as_ptr(&scan.notice).cast()), None, None);
            (WlanScan(w.handle, &w.interface, None, None, None) == 0).then_some(scan)
        }
    }
    fn next(rx: &Receiver<Cmd>, until: Option<Instant>) -> Option<Cmd> {
        let Some(until) = until else { return rx.recv().ok() };
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => Some(Cmd::Scanned(until, true)),
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn profile_for(ssid: &str, password: &str, auth: DOT11_AUTH_ALGORITHM, cipher: DOT11_CIPHER_ALGORITHM) -> Option<String> {
    profile_xml(ssid, ssid, password, auth, cipher)
}

fn profile_xml(profile: &str, ssid: &str, password: &str, auth: DOT11_AUTH_ALGORITHM, cipher: DOT11_CIPHER_ALGORITHM) -> Option<String> {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let enc = if cipher == DOT11_CIPHER_ALGO_TKIP { "TKIP" } else { "AES" };
    let (auth_name, enc_name, mode, has_key) = match auth {
        DOT11_AUTH_ALGO_80211_OPEN => ("open", "none", "manual", false),
        DOT11_AUTH_ALGO_WPA3_SAE => ("WPA3SAE", "AES", "auto", true),
        DOT11_AUTH_ALGO_RSNA_PSK => ("WPA2PSK", enc, "auto", true),
        DOT11_AUTH_ALGO_WPA_PSK => ("WPAPSK", enc, "auto", true),
        _ => return None,
    };
    if has_key && password.is_empty() {
        return None;
    }
    let key = if has_key { format!("<sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>", esc(password)) } else { String::new() };
    // Anybody can put up an open network with the same name, so those are never joined unasked.
    let s = esc(ssid);
    let name = esc(profile);
    Some(format!("<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{name}</name><SSIDConfig><SSID><name>{s}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>{mode}</connectionMode><MSM><security><authEncryption><authentication>{auth_name}</authentication><encryption>{enc_name}</encryption><useOneX>false</useOneX></authEncryption>{key}</security></MSM></WLANProfile>"))
}

fn parse_bt_addr(id: &str) -> String {
    let tail = id.rsplit('-').next().unwrap_or("");
    let hex: String = tail.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_uppercase()).collect();
    if hex.len() == 12 { hex } else { String::new() }
}

fn bt_endpoint_matches(topo_id: &str, friendly: &str, dev: &Bluetooth) -> bool {
    if !dev.addr.is_empty() {
        let hex: String = topo_id.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_uppercase()).collect();
        if hex.contains(&dev.addr) {
            return true;
        }
    }
    let name = dev.name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    let f = friendly.trim().to_ascii_lowercase();
    f == name || f.contains(&format!("({name})")) || f.starts_with(&format!("{name} "))
}

const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7fa06c40_b8f6_4c7e_8556_e8c33a12e54d);
const KSPROPERTY_ONESHOT_RECONNECT: u32 = 0;
const KSPROPERTY_ONESHOT_DISCONNECT: u32 = 1;

fn bt_control(dev: &Bluetooth, connect: bool) -> bool {
    let mut hit = false;
    unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return false;
        };
        let states = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0 | DEVICE_STATE_DISABLED.0);
        if let Ok(list) = enumerator.EnumAudioEndpoints(eAll, states) {
            let count = list.GetCount().unwrap_or(0);
            for i in 0..count {
                let Ok(ep) = list.Item(i) else { continue };
                let pkey = PROPERTYKEY { fmtid: DEVPKEY_Device_FriendlyName.fmtid, pid: DEVPKEY_Device_FriendlyName.pid };
                let friendly = ep
                    .OpenPropertyStore(STGM_READ)
                    .ok()
                    .and_then(|s| s.GetValue(&pkey).ok())
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let Ok(topo) = ep.Activate::<IDeviceTopology>(CLSCTX_ALL, None) else { continue };
                let Ok(conn) = topo.GetConnector(0) else { continue };
                let Ok(part) = conn.GetConnectedTo().and_then(|c| c.cast::<IPart>()) else { continue };
                let Ok(peer_topo) = part.GetTopologyObject() else { continue };
                let Ok(raw_id) = peer_topo.GetDeviceId() else { continue };
                let topo_id = crate::util::take(raw_id);
                if !bt_endpoint_matches(&topo_id, &friendly, dev) {
                    continue;
                }
                let w = HSTRING::from(topo_id.as_str());
                let Ok(filter) = enumerator.GetDevice(PCWSTR(w.as_ptr())) else { continue };
                let Ok(ks) = filter.Activate::<IKsControl>(CLSCTX_ALL, None) else { continue };
                let prop = KSIDENTIFIER {
                    Anonymous: KSIDENTIFIER_0 {
                        Anonymous: KSIDENTIFIER_0_0 {
                            Set: KSPROPSETID_BT_AUDIO,
                            Id: if connect { KSPROPERTY_ONESHOT_RECONNECT } else { KSPROPERTY_ONESHOT_DISCONNECT },
                            Flags: KSPROPERTY_TYPE_GET,
                        },
                    },
                };
                let mut returned = 0u32;
                if ks.KsProperty(&prop, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut returned).is_ok() {
                    hit = true;
                }
            }
        }
    }
    if hit {
        return true;
    }
    // Non-audio fallback: wake the paired Classic/BLE handle so Windows may re-establish a link.
    if connect {
        if !dev.id.is_empty() && !dev.id.starts_with("BluetoothLE#") {
            if let Ok(op) = BluetoothDevice::FromIdAsync(&HSTRING::from(dev.id.as_str())) {
                if let Ok(d) = op.join() {
                    return d.ConnectionStatus().is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
                }
            }
        }
        if let Some(le) = dev.le_id.as_deref().or_else(|| dev.id.starts_with("BluetoothLE#").then_some(dev.id.as_str())) {
            if let Ok(op) = BluetoothLEDevice::FromIdAsync(&HSTRING::from(le)) {
                if let Ok(d) = op.join() {
                    return d.ConnectionStatus().is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
                }
            }
        }
    }
    false
}

const BATTERY: &HSTRING = h!("{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2");
const BT_DRIVERS: &HSTRING = h!("System.Devices.DeviceInstanceId:~<\"BTH\"");

fn watch_batteries(tx: Sender<Cmd>, queued: Arc<std::sync::atomic::AtomicBool>) -> Result<DeviceWatcher> {
    use windows::Foundation::TypedEventHandler;
    let props: windows_collections::IIterable<HSTRING> = vec![BATTERY.clone(), h!("System.Devices.IsPresent").clone()].into();
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(BT_DRIVERS, &props, DeviceInformationKind::Device)?;
    let notify = move || {
        if !queued.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let _ = tx.send(Cmd::BatteryChanged);
        }
        Ok(())
    };
    let added = notify.clone();
    watcher.Added(&TypedEventHandler::new(move |_, _| added()))?;
    let removed = notify.clone();
    watcher.Removed(&TypedEventHandler::new(move |_, _| removed()))?;
    watcher.Updated(&TypedEventHandler::new(move |_, _| notify()))?;
    watcher.Start()?;
    Ok(watcher)
}

fn battery_for(addr: &str, levels: &[(String, u8)]) -> Option<u8> {
    if addr.len() != 12 { return None; }
    let mut matches = levels.iter().filter(|(id, v)| *v <= 100 && id.split(|c: char| !c.is_ascii_hexdigit()).any(|part| part.eq_ignore_ascii_case(addr)));
    let level = matches.next()?.1;
    matches.all(|(_, v)| *v == level).then_some(level)
}

fn paired() -> Vec<Bluetooth> {
    const CONNECTED: &HSTRING = h!("System.Devices.Aep.IsConnected");
    let ask = |selector: Result<HSTRING>, is_le: bool| -> Result<Vec<Bluetooth>> {
        let props: windows_collections::IIterable<HSTRING> = vec![CONNECTED.clone()].into();
        let all = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&selector?, &props)?.join()?;
        Ok(all
            .into_iter()
            .filter_map(|d| {
                let id = d.Id().ok()?.to_string();
                let addr = parse_bt_addr(&id);
                let on = d.Properties().ok()?.Lookup(CONNECTED).ok().and_then(|v| v.cast::<windows::Foundation::IReference<bool>>().ok()?.Value().ok()).unwrap_or(false);
                Some(Bluetooth {
                    le_id: is_le.then(|| id.clone()),
                    id,
                    addr,
                    name: d.Name().ok()?.to_string(),
                    connected: on,
                    battery: None,
                })
            })
            .collect())
    };
    let mut out = ask(BluetoothDevice::GetDeviceSelectorFromPairingState(true), false).unwrap_or_default();
    for d in ask(BluetoothLEDevice::GetDeviceSelectorFromPairingState(true), true).unwrap_or_default() {
        let found = out.iter_mut().find(|o| (!o.addr.is_empty() && o.addr == d.addr) || (o.addr.is_empty() && d.addr.is_empty() && o.name == d.name));
        match found {
            Some(o) => {
                o.connected |= d.connected;
                if o.le_id.is_none() {
                    o.le_id = d.le_id;
                }
                if o.addr.is_empty() {
                    o.addr = d.addr;
                }
            }
            None => out.push(d),
        }
    }
    // Driver instance IDs carry the Bluetooth address, even when two devices share a name.
    if out.iter().any(|d| d.connected) {
        let levels = || -> Result<Vec<(String, u8)>> {
            let props: windows_collections::IIterable<HSTRING> = vec![BATTERY.clone()].into();
            let all = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(BT_DRIVERS, &props, DeviceInformationKind::Device)?.join()?;
            Ok(all
                .into_iter()
                .filter_map(|d| {
                    let v = d.Properties().ok()?.Lookup(BATTERY).ok()?.cast::<windows::Foundation::IReference<u8>>().ok()?.Value().ok()?;
                    Some((d.Id().ok()?.to_string(), v))
                })
                .collect())
        };
        let levels = levels().unwrap_or_default();
        for dev in out.iter_mut().filter(|d| d.connected) {
            dev.battery = battery_for(&dev.addr, &levels);
        }
    }
    out.retain(|d| !d.name.is_empty());
    out.sort_by_key(|d| (!d.connected, d.name.to_lowercase()));
    out
}

pub fn start(post: Post<Net>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("network", move || {
        let queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refresh = {
            let queued = queued.clone();
            let send = own.clone();
            move || {
                if !queued.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    let _ = send.send(Cmd::Refresh);
                }
            }
        };
        let changed = refresh.clone();
        let _ = NetworkInformation::NetworkStatusChanged(&NetworkStatusChangedEventHandler::new(move |_| {
            changed();
            Ok(())
        }));
        watch_airplane(own.clone());
        let mut adapters: [Option<Radio>; 2] = [None, None];
        let mut subscriptions = [None, None];
        let mut pending_bt = None;
        let mut net = Net::default();
        let mut pending: Option<Scan> = None;
        let mut settling_until = Instant::now();
        let mut last = None;
        let mut watcher: Option<DeviceWatcher> = None;
        let battery_queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cmd = Cmd::Refresh;
        loop {
            let scan = matches!(cmd, Cmd::Scan);
            let devices = matches!(cmd, Cmd::Devices | Cmd::BatteryChanged | Cmd::WatchBatteries(true));
            match cmd {
                Cmd::WatchBatteries(on) => {
                    if let Some(w) = watcher.take() { let _ = w.Stop(); }
                    if on { watcher = watch_batteries(own.clone(), battery_queued.clone()).ok(); }
                }
                Cmd::BatteryChanged => battery_queued.store(false, std::sync::atomic::Ordering::Relaxed),
                Cmd::Scanned(until, ok) => {
                    // An answer can arrive just after its timeout, even during another scan.
                    if let Some(done) = pending.take_if(|s| s.notice.until == until) {
                        done.wlan.read(&mut net, ok && Instant::now() >= settling_until);
                    }
                }
                Cmd::Refresh => {
                    queued.store(false, std::sync::atomic::Ordering::Relaxed);
                    if let Ok(found) = radios() {
                        for (i, r) in found.into_iter().enumerate() {
                            if adapters[i] == r {
                                continue;
                            }
                            if let (Some(old), Some(token)) = (&adapters[i], subscriptions[i].take()) {
                                let _ = old.RemoveStateChanged(token);
                            }
                            let changed = refresh.clone();
                            subscriptions[i] = r.as_ref().and_then(|r| r.StateChanged(&windows::Foundation::TypedEventHandler::new(move |_, _| {
                                changed();
                                Ok(())
                            })).ok());
                            adapters[i] = r;
                        }
                    }
                    status(&mut net);
                }
                Cmd::WifiPower(on, revision) => {
                    net.power_revision = revision;
                    power(&adapters[0], on);
                }
                Cmd::BluetoothPower(on, revision) => {
                    net.power_revision = revision;
                    pending_bt = Some((revision, on));
                    // Finish the slide first. A quick reversal should not cycle the adapter.
                    later(&own, 180, Cmd::ApplyBluetooth(revision));
                }
                Cmd::ApplyBluetooth(revision) => {
                    if let Some(on) = take_bluetooth_request(&mut pending_bt, revision) {
                        power(&adapters[1], on);
                        if on {
                            later(&own, 800, Cmd::Devices);
                        } else {
                            net.bt_busy = None;
                            net.bt_failed = None;
                        }
                    }
                }
                Cmd::BluetoothToggle(dev, want) => {
                    net.bt_failed = None;
                    net.bt_busy = Some(dev.id.clone());
                    let tx = own.clone();
                    let id = dev.id.clone();
                    crate::util::thread("bluetooth", move || {
                        let ok = bt_control(&dev, want);
                        let _ = tx.send(Cmd::BluetoothDone(id, want, ok));
                    });
                }
                Cmd::BluetoothDone(id, want, started) => {
                    if net.bt_busy.as_deref() == Some(id.as_str()) {
                        net.devices = if net.bluetooth == Some(true) { paired() } else { vec![] };
                        let reached = net.devices.iter().any(|d| d.id == id && d.connected == want);
                        if reached {
                            net.bt_busy = None;
                            net.bt_failed = None;
                        } else if started {
                            later(&own, 700, Cmd::CheckBt(id, want, 11));
                        } else {
                            net.bt_busy = None;
                            net.bt_failed = Some(id);
                        }
                    }
                }
                Cmd::CheckBt(id, want, left) => {
                    if net.bt_busy.as_deref() == Some(id.as_str()) {
                        net.devices = if net.bluetooth == Some(true) { paired() } else { vec![] };
                        let reached = net.devices.iter().any(|d| d.id == id && d.connected == want);
                        if reached {
                            net.bt_busy = None;
                            net.bt_failed = None;
                        } else if left > 0 && net.bluetooth == Some(true) {
                            later(&own, 700, Cmd::CheckBt(id, want, left - 1));
                        } else {
                            net.bt_busy = None;
                            net.bt_failed = Some(id);
                        }
                    }
                }
                Cmd::Forget(ssid, profile) => {
                    let removed = Wlan::open().is_some_and(|w| {
                        net.wifi_busy.is_none() && !profile.is_empty()
                            && w.list().is_ok_and(|rows| rows.iter().any(|r| r.ssid == ssid && r.known && r.profile == profile))
                            && w.forget(&profile)
                    });
                    if removed {
                        pending = None;
                        if let Some(row) = net.networks.iter_mut().find(|r| r.ssid == ssid) {
                            row.known = false;
                            row.profile.clear();
                        }
                        if net.failed.as_ref() == Some(&ssid) {
                            net.failed = None;
                        }
                        net.forget_failed = None;
                        later(&own, 0, Cmd::Scan);
                    } else {
                        net.forget_failed = Some(ssid);
                    }
                }
                Cmd::Connect(ssid, pw) => {
                    net.forget_failed = None;
                    net.save_failed = None;
                    pending = None;
                    net.failed = None;
                    net.wifi_busy = Some(ssid.clone());
                    match Wlan::open().and_then(|w| w.connect(&ssid, pw.as_deref())) {
                        Some(save_as) => later(&own, 1500, Cmd::Check(ssid, 10, save_as)),
                        None => {
                            net.wifi_busy = None;
                            net.failed = Some(ssid);
                        }
                    }
                    if net.wifi_busy.is_none() {
                        later(&own, 0, Cmd::Scan);
                    }
                }
                Cmd::Check(ssid, left, save_as) if net.wifi_busy.as_ref() == Some(&ssid) => {
                    if let Some(w) = Wlan::open() {
                        let joined = if save_as.is_some() {
                            w.temporary_connection(&ssid)
                        } else {
                            w.list().is_ok_and(|l| l.iter().any(|r| r.ssid == ssid && r.connected))
                        };
                        if joined {
                            if let Some(profile) = save_as {
                                let replace = net.networks.iter().any(|r| r.ssid == ssid && r.known && r.profile == profile);
                                if unsafe { WlanSaveTemporaryProfile(w.handle, &w.interface, &HSTRING::from(profile), None, 0, replace, None) } != 0 {
                                    net.save_failed = Some(ssid.clone());
                                }
                            }
                            w.read(&mut net, false);
                            net.wifi_busy = None;
                        } else if left > 0 {
                            later(&own, 1500, Cmd::Check(ssid, left - 1, save_as));
                        } else {
                            net.wifi_busy = None;
                            net.failed = Some(ssid);
                        }
                    } else {
                        net.wifi_busy = None;
                        net.failed = Some(ssid);
                    }
                    if net.wifi_busy.is_none() {
                        settling_until = Instant::now() + Duration::from_secs(5);
                        later(&own, 0, Cmd::Scan);
                        later(&own, 5500, Cmd::Scan);
                    }
                }
                Cmd::Disconnect => unsafe {
                    if let Some(w) = Wlan::open() {
                        WlanDisconnect(w.handle, &w.interface, None);
                        later(&own, 500, Cmd::Scan);
                    }
                },
                _ => {}
            }
            net.flight = crate::util::reg_u32(HKEY_LOCAL_MACHINE, AIRPLANE, "") == Some(1);
            net.wifi = enabled(&adapters[0]);
            net.bluetooth = pending_bt.map(|(_, on)| on).or_else(|| enabled(&adapters[1]));
            if net.wifi != Some(true) {
                net.wifi_busy = None;
                pending = None;
            } else if scan && pending.is_none() && net.wifi_busy.is_none() {
                if let Some(w) = Wlan::open() {
                    w.read(&mut net, false);
                    if !net.blocked {
                        pending = Scan::start(w, own.clone());
                    }
                }
            }
            net.scanning = pending.is_some();
            if (devices || watcher.is_some() && last.as_ref().is_some_and(|n: &Net| n.bluetooth != net.bluetooth)) && pending_bt.is_none() {
                net.devices = if net.bluetooth == Some(true) { paired() } else { vec![] };
            }
            if last.as_ref() != Some(&net) {
                last = Some(net.clone());
                post(net.clone());
            }
            let Some(c) = Scan::next(&rx, pending.as_ref().map(|s| s.notice.until)) else { break };
            cmd = c;
        }
    });
    tx
}
fn later(tx: &Sender<Cmd>, ms: u64, c: Cmd) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        let _ = tx.send(c);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_is_matched_by_address_and_never_guessed() {
        let mut levels = vec![(r"BTHENUM\A&4142ff722e6e_C00000000".into(), 90), (r"BTHLE\DEV_EE098C878F6B".into(), 0)];
        assert_eq!(battery_for("4142FF722E6E", &levels), Some(90));
        assert_eq!(battery_for("EE098C878F6B", &levels), Some(0));
        assert_eq!(battery_for("", &levels), None);
        levels[0].1 = 255;
        assert_eq!(battery_for("4142FF722E6E", &levels), None);
        levels.push(("EE098C878F6B".into(), 70));
        assert_eq!(battery_for("EE098C878F6B", &levels), None);
    }

    #[test]
    fn parses_bt_addresses_and_matches_audio_endpoints() {
        assert_eq!(parse_bt_addr("Bluetooth#Bluetooth00:11:22:33:44:55-41:42:ff:72:2e:6e"), "4142FF722E6E");
        assert_eq!(parse_bt_addr("BluetoothLE#BluetoothLE00:11:22:33:44:55-ee:09:8c:87:8f:6b"), "EE098C878F6B");
        let dev = Bluetooth { id: "Bluetooth#a-41:42:ff:72:2e:6e".into(), addr: "4142FF722E6E".into(), name: "Buds 360".into(), ..Default::default() };
        assert!(bt_endpoint_matches(r"{2}.\\?\bthenum#{0000110b-0000-1000-8000-00805f9b34fb}_localmfg&001d#c&6e0a1d8&0&4142ff722e6e#{65e8773d}", "", &dev));
        assert!(bt_endpoint_matches(r"{2}.\\?\bthhfenum#bthhfpaudio#d&57df1f4&0&97#{65e8773d}", "Headphones (Buds 360)", &dev));
        assert!(bt_endpoint_matches("", "Buds 360 Hands-Free", &dev));
        assert!(!bt_endpoint_matches("", "Speakers (Echo Dot-07L)", &dev));
    }

    #[test]
    fn only_the_latest_bluetooth_request_reaches_the_adapter() {
        let mut pending = Some((3, true));
        assert_eq!(take_bluetooth_request(&mut pending, 1), None);
        assert_eq!(take_bluetooth_request(&mut pending, 2), None);
        assert_eq!(take_bluetooth_request(&mut pending, 3), Some(true));
        assert_eq!(take_bluetooth_request(&mut pending, 3), None);
    }

    #[test]
    fn partial_wifi_results_keep_neighbors_until_a_fresh_scan() {
        let wifi = |name: &str, connected| Wifi { ssid: name.into(), connected, ..Default::default() };
        let mut net = Net {
            networks: vec![wifi("previous", true), wifi("home", false), wifi("guest", false)],
            wifi_busy: Some("home".into()),
            ..Default::default()
        };
        net.update_networks(vec![wifi("home", false)], true);
        assert_eq!(net.networks.len(), 3);
        net.update_networks(vec![wifi("home", true)], false);
        net.wifi_busy = None;
        net.update_networks(vec![], false);
        assert_eq!(net.networks, [wifi("home", true), wifi("previous", false), wifi("guest", false)]);
        let fresh = vec![wifi("home", true), wifi("guest", false), wifi("new", false)];
        net.update_networks(fresh.clone(), true);
        assert_eq!(net.networks, fresh);
    }

    #[test]
    fn read_again_only_when_our_adapter_finishes_scanning() {
        let (tx, rx) = channel();
        let n = Notice { interface: GUID::from_u128(1), until: Instant::now(), tx };
        let notify = |interface, code: WLAN_NOTIFICATION_ACM| {
            let mut data = L2_NOTIFICATION_DATA { NotificationSource: WLAN_NOTIFICATION_SOURCE_ACM, NotificationCode: code.0 as u32, InterfaceGuid: interface, ..Default::default() };
            unsafe { scanned(&mut data, std::ptr::from_ref(&n).cast_mut().cast()) };
        };
        notify(GUID::from_u128(2), wlan_notification_acm_scan_complete);
        notify(n.interface, wlan_notification_acm_connection_complete);
        assert!(rx.try_recv().is_err());
        for code in [wlan_notification_acm_scan_complete, wlan_notification_acm_scan_fail] {
            notify(n.interface, code);
            assert!(matches!(rx.try_recv(), Ok(Cmd::Scanned(t, ok)) if t == n.until && ok == (code == wlan_notification_acm_scan_complete)));
        }
    }

    #[test]
    fn a_missing_notification_leaves_other_requests_free_and_still_updates_the_list() {
        let (tx, rx) = channel();
        tx.send(Cmd::Disconnect).unwrap();
        assert!(matches!(Scan::next(&rx, Some(Instant::now() + Duration::from_secs(4))), Some(Cmd::Disconnect)));
        let until = Instant::now();
        assert!(matches!(Scan::next(&rx, Some(until)), Some(Cmd::Scanned(t, true)) if t == until));
    }
    #[test]
    fn editing_a_named_profile_keeps_its_ssid() {
        let xml = profile_xml("home & office", "Home 5g", "example123", DOT11_AUTH_ALGO_RSNA_PSK, DOT11_CIPHER_ALGO_CCMP).unwrap();
        assert!(xml.contains("<name>home &amp; office</name><SSIDConfig><SSID><name>Home 5g</name>"));
    }

    #[test]
    fn open_profile() {
        let p = profile_for("open", "", DOT11_AUTH_ALGO_80211_OPEN, DOT11_CIPHER_ALGO_NONE).unwrap();
        assert!(
            p.contains("<authentication>open</authentication>") && p.contains("<encryption>none</encryption>") && p.contains("<connectionMode>manual</connectionMode>") && !p.contains("sharedKey")
        );
    }
    #[test]
    fn wpa2_and_wpa_profiles() {
        let wpa2_aes = profile_for("home", "secret", DOT11_AUTH_ALGO_RSNA_PSK, DOT11_CIPHER_ALGO_CCMP).unwrap();
        assert!(
            wpa2_aes.contains("<authentication>WPA2PSK</authentication>")
                && wpa2_aes.contains("<encryption>AES</encryption>")
                && wpa2_aes.contains("<connectionMode>auto</connectionMode>")
                && wpa2_aes.contains("<keyMaterial>secret</keyMaterial>")
        );
        let wpa2_tkip = profile_for("home", "secret", DOT11_AUTH_ALGO_RSNA_PSK, DOT11_CIPHER_ALGO_TKIP).unwrap();
        assert!(wpa2_tkip.contains("<authentication>WPA2PSK</authentication>") && wpa2_tkip.contains("<encryption>TKIP</encryption>"));
        let wpa_aes = profile_for("old", "secret", DOT11_AUTH_ALGO_WPA_PSK, DOT11_CIPHER_ALGO_CCMP).unwrap();
        assert!(wpa_aes.contains("<authentication>WPAPSK</authentication>") && wpa_aes.contains("<encryption>AES</encryption>"));
        let wpa_tkip = profile_for("old", "secret", DOT11_AUTH_ALGO_WPA_PSK, DOT11_CIPHER_ALGO_TKIP).unwrap();
        assert!(wpa_tkip.contains("<authentication>WPAPSK</authentication>") && wpa_tkip.contains("<encryption>TKIP</encryption>"));
    }
    #[test]
    fn wpa3_sae_profile() {
        let p = profile_for("modern", "secret", DOT11_AUTH_ALGO_WPA3_SAE, DOT11_CIPHER_ALGO_CCMP).unwrap();
        assert!(
            p.contains("<authentication>WPA3SAE</authentication>") && p.contains("<encryption>AES</encryption>") && p.contains("<connectionMode>auto</connectionMode>") && p.contains("<sharedKey>")
        );
    }
    #[test]
    fn names_cannot_break_the_profile() {
        let p = profile_for("a<b>&\"c", "p&<w\">", DOT11_AUTH_ALGO_RSNA_PSK, DOT11_CIPHER_ALGO_CCMP).unwrap();
        assert!(p.contains("<name>a&lt;b&gt;&amp;&quot;c</name>") && p.contains("<keyMaterial>p&amp;&lt;w&quot;&gt;</keyMaterial>"));
    }
    #[test]
    fn enterprise_and_empty_password_rejected() {
        for auth in [DOT11_AUTH_ALGO_RSNA, DOT11_AUTH_ALGO_WPA, DOT11_AUTH_ALGO_WPA3, DOT11_AUTH_ALGO_WPA3_ENT, DOT11_AUTH_ALGO_WPA3_ENT_192] {
            assert!(profile_for("corp", "secret", auth, DOT11_CIPHER_ALGO_CCMP).is_none());
        }
        for auth in [DOT11_AUTH_ALGO_RSNA_PSK, DOT11_AUTH_ALGO_WPA_PSK, DOT11_AUTH_ALGO_WPA3_SAE] {
            assert!(profile_for("home", "", auth, DOT11_CIPHER_ALGO_CCMP).is_none());
        }
    }
}

use windows::Win32::System::Registry::*;
const AIRPLANE: &str = r"SYSTEM\CurrentControlSet\Control\RadioManagement\SystemRadioState";
/// The radios tell of their own changes, but this one is written later, or alone when they were off already.
fn watch_airplane(tx: Sender<Cmd>) {
    let mut k = HKEY::default();
    // A computer without radios has no such key, and needs no thread for it.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(AIRPLANE), None, KEY_NOTIFY, &mut k) }.is_err() {
        return;
    }
    let k = k.0 as isize;
    crate::util::thread("airplane", move || while unsafe { RegNotifyChangeKeyValue(HKEY(k as _), false, REG_NOTIFY_CHANGE_LAST_SET, None, false) }.is_ok() && tx.send(Cmd::Refresh).is_ok() {});
}
