//! Wi-Fi station (client) setup.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::anyhow;
use esp_idf_svc::eventloop::{EspSubscription, EspSystemEventLoop, System};
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::wifi::{
    AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi, WifiEvent,
};

pub type Wifi = BlockingWifi<EspWifi<'static>>;

/// Whether the connection is up, as last seen by the supervisor loop in `main`. Lets other
/// threads check without sharing (and locking) the driver, which `connect` blocks for
/// seconds at a time.
static LINK_UP: AtomicBool = AtomicBool::new(false);

/// Records whether the connection is up (joined and holding an IP address).
pub fn set_link_up(up: bool) {
    LINK_UP.store(up, Ordering::Relaxed);
}

/// Whether the connection was up at the supervisor's last check (at most a few seconds ago).
pub fn link_up() -> bool {
    LINK_UP.load(Ordering::Relaxed)
}

/// Signal strength of the current connection, or `None` when not connected.
pub fn rssi_dbm() -> Option<i8> {
    if !link_up() {
        return None;
    }
    let mut rssi: core::ffi::c_int = 0;
    // SAFETY: `rssi` is a valid out-pointer for the duration of the call.
    esp_idf_svc::sys::esp!(unsafe { esp_idf_svc::sys::esp_wifi_sta_get_rssi(&mut rssi) }).ok()?;
    Some(rssi.clamp(i8::MIN.into(), i8::MAX.into()) as i8)
}

/// The access point the station is joined to: BSSID (its MAC address) and channel.
///
/// With a mesh network, every node shares the SSID but has its own BSSID, so this shows
/// which node the board picked.
pub fn access_point() -> Option<([u8; 6], u8)> {
    let mut info = esp_idf_svc::sys::wifi_ap_record_t::default();
    // SAFETY: `info` is a valid out-pointer for the duration of the call.
    esp_idf_svc::sys::esp!(unsafe { esp_idf_svc::sys::esp_wifi_sta_get_ap_info(&mut info) })
        .ok()?;
    Some((info.bssid, info.primary))
}

/// Formats a MAC address as `aa:bb:cc:dd:ee:ff`.
pub fn mac(bytes: [u8; 6]) -> String {
    bytes.map(|b| format!("{b:02x}")).join(":")
}

/// Logs every disconnection with the reason the driver or access point gave. Keep the
/// returned subscription alive for as long as the logging is wanted.
pub fn log_disconnects(
    sys_loop: &EspSystemEventLoop,
) -> anyhow::Result<EspSubscription<'static, System>> {
    Ok(sys_loop.subscribe::<WifiEvent, _>(|event| {
        if let WifiEvent::StaDisconnected(info) = event {
            let reason = info.reason();
            log::warn!(
                "Wi-Fi disconnected from {} (signal {} dBm): reason {reason} ({})",
                mac(info.bssid()),
                info.rssi(),
                disconnect_reason(reason)
            );
        }
    })?)
}

/// Names for the common `wifi_err_reason_t` codes (802.11 reason codes below 200,
/// ESP-IDF's own from 200).
fn disconnect_reason(reason: u16) -> &'static str {
    match reason {
        1 => "unspecified",
        2 => "auth expired",
        3 => "deauthenticated: AP is leaving or steering us away",
        4 => "disassociated: inactivity",
        5 => "AP has too many clients",
        6 => "not authenticated",
        7 => "not associated",
        8 => "disassociated: AP is leaving or steering us away",
        14 => "MIC failure",
        15 => "4-way handshake timeout",
        16 => "group key update timeout",
        23 => "802.1X auth failed",
        34 => "too many missed acks",
        200 => "beacon timeout: lost the AP",
        201 => "no AP found",
        202 => "auth failed",
        203 => "association failed",
        204 => "handshake timeout",
        205 => "connection failed",
        206 => "AP TSF reset",
        207 => "roaming",
        208 => "association comeback time too long",
        209 => "SA query timeout",
        210 => "no AP with compatible security",
        211 => "no AP within auth mode threshold",
        212 => "no AP within RSSI threshold",
        _ => "see wifi_err_reason_t",
    }
}

/// A rough description of a signal strength, for log messages.
pub fn signal_quality(rssi_dbm: i8) -> &'static str {
    match rssi_dbm {
        -55.. => "strong",
        -67..=-56 => "good",
        -75..=-68 => "weak",
        _ => "very weak",
    }
}

/// Creates the Wi-Fi driver in station mode and starts the radio, without connecting yet.
///
/// The returned driver must be kept alive for as long as Wi-Fi is needed:
/// dropping it shuts Wi-Fi down.
pub fn start(
    modem: Modem<'static>,
    sys_loop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    ssid: &str,
    password: &str,
) -> anyhow::Result<Wifi> {
    validate_password(password)?;

    // NVS lets the driver cache RF calibration data, which speeds up later boots.
    let mut wifi = BlockingWifi::wrap(EspWifi::new(modem, sys_loop.clone(), Some(nvs))?, sys_loop)?;

    wifi.set_configuration(&Configuration::Client(ClientConfiguration {
        ssid: ssid
            .try_into()
            .map_err(|_| anyhow!("Wi-Fi SSID is longer than 32 bytes"))?,
        password: password
            .try_into()
            .map_err(|_| anyhow!("Wi-Fi password is too long"))?,
        // The minimum accepted security. With a password, WPA2/WPA3 mixed-mode networks
        // also work; an empty password means an open network.
        auth_method: if password.is_empty() {
            AuthMethod::None
        } else {
            AuthMethod::WPA2Personal
        },
        ..Default::default()
    }))?;
    wifi.start()?;

    Ok(wifi)
}

/// Connects to the configured network and blocks until DHCP assigns an address.
///
/// Gives up after about 15 seconds each for joining the network and for getting an address.
pub fn connect(wifi: &mut Wifi) -> anyhow::Result<Ipv4Addr> {
    // Start from a clean state: a previous attempt may have timed out while the driver was
    // still connecting, or the connection may have lost its IP address while staying
    // associated. The error is ignored because there may be nothing to disconnect.
    let _ = wifi.disconnect();

    wifi.connect()?;
    wifi.wait_netif_up()?;

    Ok(wifi.wifi().sta_netif().get_ip_info()?.ip)
}

/// Rejects passwords the Wi-Fi driver would accept but that can never authenticate.
fn validate_password(password: &str) -> anyhow::Result<()> {
    let valid = match password.len() {
        0 => true,                                             // Open network
        8..=63 => true,                                        // WPA2/WPA3 passphrase
        64 => password.chars().all(|c| c.is_ascii_hexdigit()), // Raw hex key
        _ => false,
    };
    anyhow::ensure!(
        valid,
        "Wi-Fi password must be 8-63 characters, a 64-digit hex key, or empty for an open network"
    );

    Ok(())
}

/// Limits the Wi-Fi driver's own logging to errors.
///
/// The driver prints many radio and PHY diagnostics at info and warning level; the
/// application's log lines already report what matters.
pub fn quiet_driver_logs() {
    use esp_idf_svc::sys::{esp_log_level_set, esp_log_level_t_ESP_LOG_ERROR};

    let tags = [
        c"wifi",
        c"wifi_init",
        c"phy_init",
        c"pp",
        c"net80211",
        c"esp_netif_handlers",
    ];
    for tag in tags {
        // SAFETY: `tag` is a valid, NUL-terminated string with static lifetime.
        unsafe { esp_log_level_set(tag.as_ptr(), esp_log_level_t_ESP_LOG_ERROR) };
    }
}
