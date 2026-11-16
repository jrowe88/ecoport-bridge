//! The heater source, selected by Cargo feature.
//!
//! - `heater-replay`: plays back recorded Rinnai readings from `captures/`, compiled in.
//! - `heater-rs485`: the real heater on the RS-485 port. A CTA-2045 UCM session runs in the
//!   background and asks the heater for its operational state and a Commodity Read every
//!   10 s; each poll returns the latest answers.

#[cfg(all(feature = "heater-replay", feature = "heater-rs485"))]
compile_error!("Enable only one heater feature: `heater-replay` or `heater-rs485`.");
#[cfg(not(any(feature = "heater-replay", feature = "heater-rs485")))]
compile_error!("Enable a heater feature: `heater-replay` or `heater-rs485`.");

#[cfg(feature = "heater-replay")]
pub use replay::open;
#[cfg(all(feature = "heater-rs485", not(feature = "heater-replay")))]
pub use rs485::open;

#[cfg(feature = "heater-replay")]
mod replay {
    use bridge_core::heater::HeaterSource;
    use bridge_core::replay::ReplayHeater;

    /// A full heating cycle: running on the heat pump, then idle.
    const HEATING_CYCLE: &str =
        include_str!("../../../captures/rinnai/2026-10-04T082724-heating-cycle-1/timeline.csv");
    /// Control-panel mode changes, including vacation mode (storage capacity 0).
    const PANEL_MODES: &str =
        include_str!("../../../captures/rinnai/2026-10-04T123929-panel-modes-1/timeline.csv");

    /// Opens the replay source. It loops through both recordings forever.
    pub fn open() -> anyhow::Result<Box<dyn HeaterSource>> {
        let heater = ReplayHeater::from_csvs(&[HEATING_CYCLE, PANEL_MODES])?;
        log::info!("Replaying {} recorded heater readings", heater.len());
        Ok(Box::new(heater))
    }
}

#[cfg(all(feature = "heater-rs485", not(feature = "heater-replay")))]
mod rs485 {
    use std::sync::{Arc, Mutex};

    use bridge_core::heater::HeaterSource;
    use bridge_core::record::HeaterReading;
    use esp_idf_svc::hal::gpio::{InputPin, OutputPin};
    use esp_idf_svc::hal::uart::Uart;

    /// A reading older than this counts as no answer: the heater has missed about four
    /// polls in a row.
    const STALE_AFTER_MS: u64 = 45_000;

    /// What the heater last told the UCM session.
    #[derive(Default)]
    struct Latest {
        op_state: Option<u8>,
        /// The last Commodity Read, as a reading without op state, and when it arrived.
        commodities: Option<(HeaterReading, u64)>,
    }

    struct Rs485Heater {
        latest: Arc<Mutex<Latest>>,
    }

    impl HeaterSource for Rs485Heater {
        fn poll(&mut self) -> anyhow::Result<HeaterReading> {
            let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            let (Some(op_state), Some((reading, at))) = (latest.op_state, latest.commodities)
            else {
                anyhow::bail!("no reply from the heater yet");
            };
            let age = crate::clock::uptime_ms().saturating_sub(at);
            anyhow::ensure!(
                age <= STALE_AFTER_MS,
                "no reply from the heater for {} s",
                age / 1000
            );
            Ok(HeaterReading { op_state, ..reading })
        }

        fn is_simulated(&self) -> bool {
            false
        }
    }

    /// Turns a Commodity Read into a reading. The op state is filled in by `poll`.
    #[cfg(not(feature = "rs485-selftest"))]
    fn from_commodities(records: &[cta2045::ucm::Commodity]) -> HeaterReading {
        use cta2045::ucm::commodity;

        let find = |code| records.iter().find(|c| c.code == code);
        // "Not supported" and missing records read as 0, like the replay recordings.
        let wh = |v: Option<u64>| v.map_or(0, |v| u32::try_from(v).unwrap_or(u32::MAX));
        let electricity = find(commodity::ELECTRICITY_CONSUMED);
        HeaterReading {
            op_state: 0,
            electricity_rate_w: wh(electricity.and_then(|c| c.rate)),
            electricity_cumulative_wh: wh(electricity.and_then(|c| c.cumulative)),
            total_storage_capacity_wh: wh(
                find(commodity::TOTAL_STORAGE_CAPACITY).and_then(|c| c.cumulative),
            ),
            present_energy_take_wh: wh(
                find(commodity::PRESENT_STORAGE_CAPACITY).and_then(|c| c.cumulative),
            ),
        }
    }

    /// Opens the RS-485 port and starts the UCM session on it.
    ///
    /// With `rs485-selftest`, runs the loopback test instead, and every poll fails.
    pub fn open(
        uart: impl Uart + 'static,
        tx: impl OutputPin + 'static,
        rx: impl InputPin + 'static,
        de: impl OutputPin + 'static,
    ) -> anyhow::Result<Box<dyn HeaterSource>> {
        let latest = Arc::new(Mutex::new(Latest::default()));

        #[cfg(feature = "rs485-selftest")]
        crate::rs485::spawn_selftest(uart, tx, rx, de)?;

        #[cfg(not(feature = "rs485-selftest"))]
        {
            use cta2045::ucm::Event;

            let shared = latest.clone();
            let on_event = move |event: &Event| {
                let mut latest = shared.lock().unwrap_or_else(|e| e.into_inner());
                match event {
                    Event::OpState(state) => latest.op_state = Some(*state),
                    Event::CommodityRead(records) => {
                        latest.commodities =
                            Some((from_commodities(records), crate::clock::uptime_ms()));
                    }
                    _ => {}
                }
            };
            crate::rs485::spawn_ucm(crate::rs485::open(uart, tx, rx, de)?, on_event)?;
        }

        Ok(Box::new(Rs485Heater { latest }))
    }
}
