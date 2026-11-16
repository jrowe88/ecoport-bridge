//! RS-485 link to the heater's CTA-2045 port.
//!
//! The board's SP3485 transceiver is on UART1. ESP-IDF's RS-485 half-duplex mode drives the
//! transceiver's driver-enable line from the UART's RTS pin, raising it only while bytes are
//! being sent.

use std::thread;
use std::time::Duration;

#[cfg(not(feature = "rs485-selftest"))]
use cta2045::ucm::{hex, Event, Session};
use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::gpio::{AnyInputPin, InputPin, OutputPin};
use esp_idf_svc::hal::uart::{config, Uart, UartDriver};
use esp_idf_svc::hal::units::Hertz;

/// CTA-2045 serial settings are 19,200 baud, 8 data bits, no parity, 1 stop bit
/// (the last three are the driver's defaults).
const BAUD: Hertz = Hertz(19_200);

/// Read timeout in the self-test, and the most a send may take.
const INTER_BYTE_TIMEOUT: Duration = Duration::from_millis(100);

/// How long each UCM loop pass waits for received bytes.
#[cfg(not(feature = "rs485-selftest"))]
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Stack size for the receive thread. Most of it is headroom for log formatting.
const TASK_STACK_SIZE: usize = 6144;

/// Opens the UART in RS-485 half-duplex mode, with `de` as the driver-enable pin.
#[cfg(not(feature = "rs485-selftest"))]
pub fn open<'d>(
    uart: impl Uart + 'd,
    tx: impl OutputPin + 'd,
    rx: impl InputPin + 'd,
    de: impl OutputPin + 'd,
) -> anyhow::Result<UartDriver<'d>> {
    let config = config::Config::default()
        .baudrate(BAUD)
        .mode(config::Mode::RS485HalfDuplex);

    Ok(UartDriver::new(
        uart,
        tx,
        rx,
        None::<AnyInputPin>,
        Some(de),
        &config,
    )?)
}

/// How often the UCM asks the heater for its state and a Commodity Read.
#[cfg(not(feature = "rs485-selftest"))]
const KEEPALIVE_MS: u64 = 10_000;

/// Spawns the thread that runs the CTA-2045 UCM session on the bus.
///
/// It answers everything the heater sends and polls it every [`KEEPALIVE_MS`] with
/// read-only queries (see [`cta2045::ucm`]). Every event is logged, then passed to
/// `on_event`.
#[cfg(not(feature = "rs485-selftest"))]
pub fn spawn_ucm(
    uart: UartDriver<'static>,
    on_event: impl FnMut(&Event) + Send + 'static,
) -> anyhow::Result<()> {
    thread::Builder::new()
        .name("rs485_ucm".into())
        .stack_size(TASK_STACK_SIZE)
        .spawn(move || run_ucm(&uart, on_event))?;

    Ok(())
}

/// Body of the UCM thread. Never returns.
#[cfg(not(feature = "rs485-selftest"))]
fn run_ucm(uart: &UartDriver, mut on_event: impl FnMut(&Event)) {
    // SAFETY: No preconditions.
    let seed = unsafe { esp_idf_svc::sys::esp_random() };
    let mut session = Session::new(crate::clock::uptime_ms(), KEEPALIVE_MS, seed);
    let mut buf = [0u8; 128];
    // One RTOS tick (10 ms): the loop's time resolution.
    let poll = TickType::from(POLL_INTERVAL).ticks();
    let tx_timeout = TickType::from(INTER_BYTE_TIMEOUT).ticks();

    loop {
        // An idle line ends the read with ESP_ERR_TIMEOUT rather than Ok(0).
        let read = match uart.read(&mut buf, poll) {
            Err(e) if e.code() == esp_idf_svc::sys::ESP_ERR_TIMEOUT => Ok(0),
            other => other,
        };
        let now = crate::clock::uptime_ms();
        match read {
            Ok(n) => session.receive(&buf[..n], now),
            Err(e) => {
                log::warn!("RS-485 read failed: {e}");
                thread::sleep(INTER_BYTE_TIMEOUT);
            }
        }

        if let Some(tx) = session.tick(crate::clock::uptime_ms()) {
            // Half-duplex mode raises DE for exactly as long as the bytes take to send.
            if let Err(e) = uart.write(&tx).and_then(|_| uart.wait_tx_done(tx_timeout)) {
                log::warn!("RS-485 send failed: {e}");
            }
        }

        for event in session.drain_events() {
            log_event(&event);
            on_event(&event);
        }
    }
}

#[cfg(not(feature = "rs485-selftest"))]
fn log_event(event: &Event) {
    match event {
        Event::Received { raw, note } => log::info!("RX {} | {note}", hex(raw)),
        Event::Sent { raw, label, attempt: 0 } => log::info!("TX {} | {label}", hex(raw)),
        Event::Sent { raw, label, attempt } => {
            log::info!("TX {} | {label} (retry {attempt})", hex(raw));
        }
        Event::NoAck { label, giving_up: true, .. } => {
            log::warn!("No ACK for {label}; giving up");
        }
        Event::NoAck { label, .. } => log::warn!("No ACK for {label}; will retry"),
        Event::DroppedPartial(n) => log::warn!("Discarded {n} bytes of an incomplete packet"),
        // Already described by the Received note.
        Event::OpState(_) | Event::CommodityRead(_) | Event::DeviceInfo(_) => {}
    }
}

/// Spawns a thread that checks the whole RS-485 path on the bench: UART TX, transceiver
/// driver, A/B, transceiver receiver, UART RX.
///
/// Every 2 seconds it sends a pattern and expects the same bytes back. That only happens
/// with the transceiver's /RE tied to GND, so the receiver listens while the driver sends;
/// with DE and /RE tied together, as on the board, every round fails. Don't run this on a
/// heater: it transmits.
///
/// The UART runs in normal (full-duplex) mode with DE driven by hand: in RS-485 half-duplex
/// mode the ESP32-C6's UART ignores its RX pin while transmitting, so it would never see
/// the echo.
#[cfg(feature = "rs485-selftest")]
pub fn spawn_selftest(
    uart: impl Uart + 'static,
    tx: impl OutputPin + 'static,
    rx: impl InputPin + 'static,
    de: impl OutputPin + 'static,
) -> anyhow::Result<()> {
    use esp_idf_svc::hal::gpio::{AnyOutputPin, PinDriver};

    let config = config::Config::default().baudrate(BAUD);
    let uart = UartDriver::new(
        uart,
        tx,
        rx,
        None::<AnyInputPin>,
        None::<AnyOutputPin>,
        &config,
    )?;
    let mut de = PinDriver::output(de)?;
    de.set_low()?;

    thread::Builder::new()
        .name("rs485_test".into())
        .stack_size(TASK_STACK_SIZE)
        .spawn(move || selftest(&uart, &mut de))?;

    Ok(())
}

#[cfg(feature = "rs485-selftest")]
fn selftest(
    uart: &UartDriver,
    de: &mut esp_idf_svc::hal::gpio::PinDriver<'static, esp_idf_svc::hal::gpio::Output>,
) {
    const ROUND_INTERVAL: Duration = Duration::from_secs(2);
    let timeout = TickType::from(INTER_BYTE_TIMEOUT).ticks();
    let (mut passed, mut failed) = (0u32, 0u32);

    log::warn!("RS-485 self-test: transmitting. /RE must be tied to GND.");
    for round in 0u32.. {
        // Changes every round, so a stale echo can't pass, and covers all-zeros and
        // all-ones bytes and alternating bits.
        let r = round.to_le_bytes();
        let sent = [0x55, 0xaa, 0x00, 0xff, r[0], r[1], 0x08, 0x01];

        if let Err(e) = uart.clear_rx() {
            log::warn!("RS-485 self-test: couldn't clear RX: {e}");
        }
        let result = de
            .set_high()
            .and_then(|_| uart.write(&sent))
            .and_then(|_| uart.wait_tx_done(timeout));
        let _ = de.set_low();
        if let Err(e) = result {
            log::warn!("RS-485 self-test: send failed: {e}");
        }

        let mut got = Vec::with_capacity(sent.len());
        let mut buf = [0u8; 32];
        while got.len() < sent.len() {
            match uart.read(&mut buf, timeout) {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }

        if got == sent {
            passed += 1;
            log::info!("RS-485 self-test PASS ({passed} passed, {failed} failed): {}", hex(&got));
        } else {
            failed += 1;
            log::warn!(
                "RS-485 self-test FAIL ({passed} passed, {failed} failed): sent {}, got {}",
                hex(&sent),
                if got.is_empty() { "nothing".into() } else { hex(&got) }
            );
        }
        thread::sleep(ROUND_INTERVAL);
    }
}

/// Formats bytes as space-separated hex, matching the capture tools (`08 01 00 00 7e cd`).
#[cfg(feature = "rs485-selftest")]
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}
