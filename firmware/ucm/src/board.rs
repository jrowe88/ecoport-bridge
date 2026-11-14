//! What differs between the boards the firmware runs on, selected by Cargo feature.
//!
//! Rev A: WS2812 data on GPIO20 (through a 74AHCT125 level shifter), and the RS-485
//! transceiver on UART1 (TX GPIO8, RX GPIO11, driver enable GPIO10). The dev kit drives its
//! onboard LED on GPIO8 instead, so `board-devkit` can't be combined with `heater-rs485`.

#[cfg(all(feature = "board-devkit", feature = "board-rev-a"))]
compile_error!("Enable only one board feature: `board-devkit` or `board-rev-a`.");
#[cfg(not(any(feature = "board-devkit", feature = "board-rev-a")))]
compile_error!("Enable a board feature: `board-devkit` or `board-rev-a`.");
#[cfg(all(feature = "board-devkit", feature = "heater-rs485"))]
compile_error!("`heater-rs485` needs `board-rev-a`: on the dev kit, GPIO8 is the LED, not RS-485 TX.");

/// Number of WS2812 LEDs on the chain: the dev kit has its onboard LED only.
#[cfg(feature = "board-devkit")]
pub const LED_COUNT: usize = 1;

/// Number of WS2812 LEDs on the chain: LED 0 shows network and upload status, LED 1 the
/// heater.
#[cfg(all(feature = "board-rev-a", not(feature = "board-devkit")))]
pub const LED_COUNT: usize = 2;
