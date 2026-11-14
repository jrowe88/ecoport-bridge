//! RS-485 link to the heater's CTA-2045 port.
//!
//! The board's SP3485 transceiver is on UART1. ESP-IDF's RS-485 half-duplex mode drives the
//! transceiver's driver-enable line from the UART's RTS pin, raising it only while bytes are
//! being sent.

use std::thread;
use std::time::Duration;

#[cfg(not(feature = "rs485-selftest"))]
use cta2045::StreamParser;
use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::gpio::{AnyInputPin, InputPin, OutputPin};
use esp_idf_svc::hal::uart::{config, Uart, UartDriver};
use esp_idf_svc::hal::units::Hertz;

/// CTA-2045 serial settings are 19,200 baud, 8 data bits, no parity, 1 stop bit
/// (the last three are the driver's defaults).
const BAUD: Hertz = Hertz(19_200);

/// A gap this long with no bytes ends any partial packet, which is then discarded.
const INTER_BYTE_TIMEOUT: Duration = Duration::from_millis(100);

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

/// Spawns a thread that logs every packet the heater sends.
///
/// Receive only: nothing is transmitted, so this is safe to run on a live heater during
/// bring-up.
#[cfg(not(feature = "rs485-selftest"))]
pub fn spawn_monitor(uart: UartDriver<'static>) -> anyhow::Result<()> {
    thread::Builder::new()
        .name("rs485_rx".into())
        .stack_size(TASK_STACK_SIZE)
        .spawn(move || monitor(&uart))?;

    Ok(())
}

/// Body of the receive thread. Never returns.
#[cfg(not(feature = "rs485-selftest"))]
fn monitor(uart: &UartDriver) {
    let mut parser = StreamParser::new();
    let mut buf = [0u8; 128];
    let timeout = TickType::from(INTER_BYTE_TIMEOUT).ticks();

    loop {
        // An idle line ends the read with ESP_ERR_TIMEOUT rather than Ok(0).
        let read = match uart.read(&mut buf, timeout) {
            Err(e) if e.code() == esp_idf_svc::sys::ESP_ERR_TIMEOUT => Ok(0),
            other => other,
        };
        match read {
            Ok(0) => {
                let stale = parser.flush_stale();
                if stale > 0 {
                    log::warn!("Discarded {stale} bytes of an incomplete packet");
                }
            }
            Ok(n) => {
                let dropped_before = parser.dropped_bytes();
                for frame in parser.feed(&buf[..n]) {
                    log::info!("RX {}", hex(&frame.raw));
                }
                let dropped = parser.dropped_bytes() - dropped_before;
                if dropped > 0 {
                    log::warn!("Skipped {dropped} junk bytes");
                }
            }
            Err(e) => {
                log::warn!("RS-485 read failed: {e}");
                thread::sleep(INTER_BYTE_TIMEOUT);
            }
        }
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
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}
