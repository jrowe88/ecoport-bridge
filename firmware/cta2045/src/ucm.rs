//! A minimal, read-only CTA-2045 UCM (communication module).
//!
//! [`Session`] answers everything the appliance (the SGD) sends and asks it, every
//! `keepalive`, for its operational state and a Commodity Read. It never sends shed, load-up
//! or any other control command: the only Basic DR messages it originates are "Outside comm
//! status: good" and "Query operational state".
//!
//! Pure protocol logic with no I/O: the caller feeds received bytes in with
//! [`Session::receive`], calls [`Session::tick`] every few milliseconds and writes whatever
//! it returns, and reads what happened from [`Session::drain_events`]. Time is passed in as
//! milliseconds from any fixed starting point.
//!
//! Ported from `python/src/ecoport/cta2045/ucm.py` and the session loop in `tools/ucm.py`,
//! including the timing learned from the Rinnai REHP65 (see `docs/protocol.md`).
//! Section numbers refer to ANSI/CTA-2045-B.

use std::collections::VecDeque;

use crate::framing::{frame, Frame, StreamParser, LINK_ACK, LINK_NAK_PREFIX};

pub const BASIC_DR: [u8; 2] = [0x08, 0x01];
pub const INTERMEDIATE_DR: [u8; 2] = [0x08, 0x02];
pub const DATA_LINK: [u8; 2] = [0x08, 0x03];
const SUPPORTED_TYPES: [[u8; 2]; 3] = [BASIC_DR, INTERMEDIATE_DR, DATA_LINK];

const NAK_UNSUPPORTED_TYPE: u8 = 0x06;
const NAK_REQUEST_NOT_SUPPORTED: u8 = 0x07;

const DL_MAX_PAYLOAD_QUERY: u8 = 0x18;
const DL_MAX_PAYLOAD_RESPONSE: u8 = 0x19;
/// Our max payload: 0x07 = 256 bytes, the Level 2 minimum (§22.4.1.1.4).
const MAX_PAYLOAD_INDICATOR: u8 = 0x07;

const BASIC_APP_ACK: u8 = 0x03;
const BASIC_APP_NAK: u8 = 0x04;
const BASIC_OUTSIDE_COMM_STATUS: u8 = 0x0E;
const BASIC_CUSTOMER_OVERRIDE: u8 = 0x11;
const BASIC_OPSTATE_QUERY: u8 = 0x12;
const BASIC_OPSTATE_RESPONSE: u8 = 0x13;
const BASIC_SLEEP: u8 = 0x14;
const BASIC_WAKE: u8 = 0x15;

/// Commodity codes (§11.3.1), with the "measured" bit (0x80) removed.
pub mod commodity {
    pub const ELECTRICITY_CONSUMED: u8 = 0;
    pub const TOTAL_STORAGE_CAPACITY: u8 = 6;
    pub const PRESENT_STORAGE_CAPACITY: u8 = 7;
}

// Timing, in milliseconds.
/// Link ACK/NAK goes out 40-200 ms after the end of a message (tMA).
const LINK_REPLY_DELAY: u64 = 60;
/// Wait after our link ACK before an application reply. The spec allows >= 100 ms, but the
/// Rinnai drops replies sent ~150 ms after our ACK; 1 s works every time.
const APP_REPLY_DELAY: u64 = 1_000;
/// How long to wait for the link ACK of a message we sent (tMA max 200 ms, plus margin).
const ACK_TIMEOUT: u64 = 300;
/// Don't start talking within this long of the last received byte.
const BUS_IDLE: u64 = 40;
/// A message must complete within 500 ms (tML); older partial bytes are junk.
const STALE_PARTIAL: u64 = 500;
/// Gap between our own messages once the previous one is acknowledged.
const MESSAGE_GAP: u64 = 1_000;
/// The Rinnai's discovery round sends 4 frames ~300 ms apart: don't start a request inside
/// one.
const SGD_QUIET: u64 = 600;
/// Retries for a message that gets no link ACK (§6.1.5.2).
const MAX_RETRIES: u8 = 3;

/// One Commodity Read record (§11.3.1.2). `None` means "not supported" (all ones).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commodity {
    /// Commodity code, see [`commodity`].
    pub code: u8,
    /// True if measured, false if estimated.
    pub measured: bool,
    /// Instantaneous rate (W for electricity).
    pub rate: Option<u64>,
    /// Cumulative amount (Wh for electricity and storage).
    pub cumulative: Option<u64>,
}

/// The fixed part of a GetInformation reply (§11.1.1.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub cta2045_version: String,
    pub vendor_id: u16,
    pub device_type: u16,
    pub device_revision: u16,
    pub capability_bitmap: u32,
}

/// Something that happened on the link.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A packet arrived. `note` says what it is.
    Received { raw: Vec<u8>, note: String },
    /// We sent a packet.
    Sent {
        raw: Vec<u8>,
        label: &'static str,
        attempt: u8,
    },
    /// A message we sent got no link ACK in time.
    NoAck {
        label: &'static str,
        attempt: u8,
        giving_up: bool,
    },
    /// Partial packet bytes were discarded after the line went quiet.
    DroppedPartial(usize),
    /// The SGD reported its operational state (0 idle, 1 running, ...).
    OpState(u8),
    /// The SGD answered a Commodity Read.
    CommodityRead(Vec<Commodity>),
    /// The SGD answered GetInformation.
    DeviceInfo(DeviceInfo),
}

#[derive(Debug, Clone)]
struct Outgoing {
    label: &'static str,
    data: Vec<u8>,
    /// Earliest send time (link replies only).
    due: u64,
    attempt: u8,
    /// A reply to the SGD: may be sent during the SGD's discovery round.
    reply: bool,
}

impl Outgoing {
    fn message(label: &'static str, data: Vec<u8>, reply: bool) -> Self {
        Self {
            label,
            data,
            due: 0,
            attempt: 0,
            reply,
        }
    }
}

/// The UCM side of one CTA-2045 link.
pub struct Session {
    parser: StreamParser,
    /// Link ACK/NAKs waiting for their send time. Sent before anything else.
    link_replies: VecDeque<Outgoing>,
    /// Messages that need a link ACK, sent one at a time.
    messages: VecDeque<Outgoing>,
    /// The message waiting for its link ACK, and when it was sent.
    awaiting: Option<(Outgoing, u64)>,
    last_rx: Option<u64>,
    next_message_at: u64,
    sgd_quiet_until: u64,
    keepalive: u64,
    next_keepalive: u64,
    rng: u32,
    events: Vec<Event>,
}

impl Session {
    /// Starts a session that probes the SGD now and then sends the keepalive queries every
    /// `keepalive_ms` (0 = never). `seed` randomizes retry back-off; any non-zero value.
    pub fn new(now_ms: u64, keepalive_ms: u64, seed: u32) -> Self {
        let mut session = Self::passive(seed);
        for (label, data) in probe_sequence() {
            session.queue(label, data);
        }
        session.keepalive = keepalive_ms;
        session.next_keepalive = now_ms + keepalive_ms;
        session
    }

    /// A session that only answers the SGD and never starts a conversation itself.
    pub fn passive(seed: u32) -> Self {
        Self {
            parser: StreamParser::new(),
            link_replies: VecDeque::new(),
            messages: VecDeque::new(),
            awaiting: None,
            last_rx: None,
            next_message_at: 0,
            sgd_quiet_until: 0,
            keepalive: 0,
            next_keepalive: 0,
            rng: seed.max(1),
            events: Vec::new(),
        }
    }

    /// Feeds bytes received from the bus.
    pub fn receive(&mut self, data: &[u8], now_ms: u64) {
        if data.is_empty() {
            return;
        }
        self.last_rx = Some(now_ms);
        for packet in self.parser.feed(data) {
            self.handle(&packet, now_ms);
        }
    }

    /// Advances timers. Returns bytes to transmit now, if any; the caller should send them
    /// straight away (and call `tick` again soon, since only one packet goes out per call).
    pub fn tick(&mut self, now_ms: u64) -> Option<Vec<u8>> {
        let quiet = self.last_rx.is_none_or(|t| now_ms.saturating_sub(t) > STALE_PARTIAL);
        if quiet && !self.parser.pending().is_empty() {
            let dropped = self.parser.flush_stale();
            self.events.push(Event::DroppedPartial(dropped));
        }
        self.check_ack_timeout(now_ms);
        // A round starts only once the previous one (or the startup probe) is finished, so
        // rounds never overlap or pile up while the heater isn't answering.
        let busy = self.awaiting.is_some() || !self.messages.is_empty();
        if self.keepalive > 0 && now_ms >= self.next_keepalive && !busy {
            self.next_keepalive = now_ms + self.keepalive;
            for (label, data) in keepalive_sequence() {
                self.queue(label, data);
            }
        }
        self.send_due(now_ms)
    }

    /// Takes the events since the last call.
    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn queue(&mut self, label: &'static str, data: Vec<u8>) {
        self.messages.push_back(Outgoing::message(label, data, false));
    }

    fn handle(&mut self, packet: &Frame, now: u64) {
        let mut reaction = react(packet);

        if packet.is_link_control() {
            if let Some((sent, _)) = self.awaiting.take() {
                reaction.note = format!("{} for {}", reaction.note, sent.label);
                self.next_message_at = now + MESSAGE_GAP;
            }
            self.events.push(Event::Received {
                raw: packet.raw.clone(),
                note: reaction.note,
            });
            return;
        }

        self.events.push(Event::Received {
            raw: packet.raw.clone(),
            note: reaction.note,
        });
        self.events.append(&mut reaction.events);

        if let Some(reply) = reaction.link_reply {
            self.sgd_quiet_until = now + SGD_QUIET;
            self.link_replies.push_back(Outgoing {
                due: now + LINK_REPLY_DELAY,
                ..Outgoing::message("link reply", reply, true)
            });
        }
        let replied = !reaction.app_replies.is_empty();
        for (i, (label, data)) in reaction.app_replies.into_iter().enumerate() {
            // A repeated query supersedes any unsent reply to the previous one (the Rinnai
            // NAKs duplicate max-payload responses with 15 07).
            self.messages.retain(|m| m.data != data);
            // Replies jump the queue but still wait for their own link ACK.
            self.messages.insert(i, Outgoing::message(label, data, true));
        }
        if replied {
            self.next_message_at = self
                .next_message_at
                .max(now + LINK_REPLY_DELAY + APP_REPLY_DELAY);
        }
    }

    fn check_ack_timeout(&mut self, now: u64) {
        let Some((_, sent_at)) = &self.awaiting else {
            return;
        };
        if now.saturating_sub(*sent_at) < ACK_TIMEOUT {
            return;
        }
        let (mut pending, _) = self.awaiting.take().expect("checked above");
        let giving_up = pending.attempt >= MAX_RETRIES;
        self.events.push(Event::NoAck {
            label: pending.label,
            attempt: pending.attempt,
            giving_up,
        });
        if giving_up {
            self.next_message_at = now + MESSAGE_GAP;
        } else {
            pending.attempt += 1;
            self.messages.push_front(pending);
            self.next_message_at = now + self.random_between(100, 2_000);
        }
    }

    fn bus_idle(&self, now: u64) -> bool {
        self.parser.pending().is_empty()
            && self.last_rx.is_none_or(|t| now.saturating_sub(t) >= BUS_IDLE)
    }

    fn send_due(&mut self, now: u64) -> Option<Vec<u8>> {
        if let Some(reply) = self.link_replies.front() {
            if reply.due <= now {
                let reply = self.link_replies.pop_front().expect("checked above");
                return Some(self.sent(&reply));
            }
            return None;
        }
        let front = self.messages.front()?;
        let ready = self.awaiting.is_none()
            && now >= self.next_message_at
            && (front.reply || now >= self.sgd_quiet_until)
            && self.bus_idle(now);
        if !ready {
            return None;
        }
        let message = self.messages.pop_front().expect("checked above");
        let data = self.sent(&message);
        self.awaiting = Some((message, now));
        Some(data)
    }

    fn sent(&mut self, item: &Outgoing) -> Vec<u8> {
        self.events.push(Event::Sent {
            raw: item.data.clone(),
            label: item.label,
            attempt: item.attempt,
        });
        item.data.clone()
    }

    /// xorshift32: good enough to spread out retries.
    fn random_between(&mut self, low: u64, high: u64) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        low + u64::from(self.rng) % (high - low)
    }
}

/// What to do about one received packet.
#[derive(Default)]
struct Reaction {
    link_reply: Option<Vec<u8>>,
    app_replies: Vec<(&'static str, Vec<u8>)>,
    note: String,
    events: Vec<Event>,
}

impl Reaction {
    fn ack(note: impl Into<String>) -> Self {
        Self {
            link_reply: Some(LINK_ACK.to_vec()),
            note: note.into(),
            ..Self::default()
        }
    }

    fn nak(code: u8, note: impl Into<String>) -> Self {
        Self {
            link_reply: Some(vec![LINK_NAK_PREFIX, code]),
            note: note.into(),
            ..Self::default()
        }
    }

    fn with_reply(mut self, label: &'static str, data: Vec<u8>) -> Self {
        self.app_replies.push((label, data));
        self
    }

    fn with_event(mut self, event: Event) -> Self {
        self.events.push(event);
        self
    }
}

fn react(packet: &Frame) -> Reaction {
    if packet.is_link_ack() {
        return Reaction {
            note: "link ACK".into(),
            ..Reaction::default()
        };
    }
    if packet.is_link_nak() {
        let code = packet.raw[1];
        return Reaction {
            note: format!("link NAK 0x{code:02X} ({})", link_nak_reason(code)),
            ..Reaction::default()
        };
    }
    // The stream parser only returns frames with a valid checksum.
    let msg_type = packet.msg_type().expect("not a link ACK/NAK");
    let payload = packet.payload();
    if !SUPPORTED_TYPES.contains(&msg_type) {
        return Reaction::nak(NAK_UNSUPPORTED_TYPE, "unsupported message type");
    }
    if payload.is_empty() {
        return Reaction::ack(format!(
            "supported query {:02x} {:02x}",
            msg_type[0], msg_type[1]
        ));
    }
    match msg_type {
        DATA_LINK => data_link(payload),
        BASIC_DR => basic(payload),
        _ => intermediate(payload),
    }
}

fn data_link(payload: &[u8]) -> Reaction {
    match payload[0] {
        DL_MAX_PAYLOAD_QUERY => Reaction::ack("max payload query").with_reply(
            "Max payload response",
            frame(DATA_LINK, &[DL_MAX_PAYLOAD_RESPONSE, MAX_PAYLOAD_INDICATOR]),
        ),
        DL_MAX_PAYLOAD_RESPONSE if payload.len() >= 2 => Reaction::ack(format!(
            "SGD max payload indicator 0x{:02X}",
            payload[1]
        )),
        // Power mode, bit rate, slot number etc.: keep the defaults (§9.1).
        opcode => Reaction::nak(
            NAK_REQUEST_NOT_SUPPORTED,
            format!("data-link opcode 0x{opcode:02X}"),
        ),
    }
}

fn basic(payload: &[u8]) -> Reaction {
    let &[opcode1, opcode2] = payload else {
        return Reaction::ack("basic DR message with bad length")
            .with_reply("App NAK length", basic_message(BASIC_APP_NAK, 0x04));
    };
    match opcode1 {
        BASIC_OPSTATE_RESPONSE => Reaction::ack(format!(
            "operational state {opcode2} ({})",
            operational_state_name(opcode2)
        ))
        .with_event(Event::OpState(opcode2)),
        BASIC_APP_ACK => Reaction::ack(format!("app ACK of opcode 0x{opcode2:02X}")),
        BASIC_APP_NAK => Reaction::ack(format!(
            "app NAK reason 0x{opcode2:02X} ({})",
            app_nak_reason(opcode2)
        )),
        BASIC_CUSTOMER_OVERRIDE | BASIC_SLEEP | BASIC_WAKE => {
            let what = match opcode1 {
                BASIC_CUSTOMER_OVERRIDE => "customer override",
                BASIC_SLEEP => "sleep",
                _ => "wake",
            };
            Reaction::ack(format!("{what} (value 0x{opcode2:02X})"))
                .with_reply("App ACK", basic_message(BASIC_APP_ACK, opcode1))
        }
        _ => Reaction::ack(format!("unhandled basic opcode 0x{opcode1:02X}"))
            .with_reply("App NAK opcode unsupported", basic_message(BASIC_APP_NAK, 0x01)),
    }
}

fn intermediate(payload: &[u8]) -> Reaction {
    // Replies set bit 7 of opcode 2 and carry a response code, except activation (0A) and
    // preference (0B) replies.
    if payload.len() >= 3 && payload[1] & 0x80 != 0 && !matches!(payload[0], 0x0A | 0x0B) {
        let code = payload[2];
        if code != 0 {
            return Reaction::ack(format!(
                "intermediate reply {:02X} {:02X}: code 0x{code:02X} ({})",
                payload[0],
                payload[1],
                response_code_name(code)
            ));
        }
    }
    match payload {
        [0x06, 0x80, ..] => {
            let records = parse_commodity_read(payload);
            let note = format!("CommodityRead reply: {}", describe_commodities(&records));
            Reaction::ack(note).with_event(Event::CommodityRead(records))
        }
        [0x01, 0x81, ..] => match parse_device_info(payload) {
            Some(info) => Reaction::ack(format!(
                "GetInformation reply: CTA-2045 version {:?}, vendor 0x{:04X}, device type \
                 0x{:04X}, revision {}, capabilities 0x{:08X}",
                info.cta2045_version,
                info.vendor_id,
                info.device_type,
                info.device_revision,
                info.capability_bitmap
            ))
            .with_event(Event::DeviceInfo(info)),
            None => Reaction::ack("GetInformation reply (too short)"),
        },
        _ => Reaction::ack(format!("intermediate DR payload {}", hex(payload))),
    }
}

/// Decodes a Commodity Read reply payload: 13-byte records after the 3-byte header.
pub fn parse_commodity_read(payload: &[u8]) -> Vec<Commodity> {
    payload
        .get(3..)
        .unwrap_or_default()
        .as_chunks::<13>()
        .0
        .iter()
        .map(|record| Commodity {
            code: record[0] & 0x7F,
            measured: record[0] & 0x80 != 0,
            rate: u48(&record[1..7]),
            cumulative: u48(&record[7..13]),
        })
        .collect()
}

/// Decodes the fixed part of a GetInformation reply payload.
pub fn parse_device_info(payload: &[u8]) -> Option<DeviceInfo> {
    let p = payload.get(..15)?;
    let version = &p[3..5];
    let version = version.split(|&b| b == 0).next().unwrap_or_default();
    Some(DeviceInfo {
        cta2045_version: String::from_utf8_lossy(version).into_owned(),
        vendor_id: u16::from_be_bytes([p[5], p[6]]),
        device_type: u16::from_be_bytes([p[7], p[8]]),
        device_revision: u16::from_be_bytes([p[9], p[10]]),
        capability_bitmap: u32::from_be_bytes([p[11], p[12], p[13], p[14]]),
    })
}

fn u48(raw: &[u8]) -> Option<u64> {
    let value = raw.iter().fold(0u64, |acc, &b| acc << 8 | u64::from(b));
    (value != 0xFFFF_FFFF_FFFF).then_some(value)
}

fn describe_commodities(records: &[Commodity]) -> String {
    let show = |v: Option<u64>| v.map_or_else(|| "n/a".to_string(), |v| v.to_string());
    records
        .iter()
        .map(|c| {
            let name = match c.code {
                commodity::ELECTRICITY_CONSUMED => "electricity",
                commodity::TOTAL_STORAGE_CAPACITY => "capacity",
                commodity::PRESENT_STORAGE_CAPACITY => "take",
                _ => "commodity",
            };
            format!(
                "{name}[{}] rate={} cumulative={}{}",
                c.code,
                show(c.rate),
                show(c.cumulative),
                if c.measured { " (measured)" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn basic_message(opcode1: u8, opcode2: u8) -> Vec<u8> {
    frame(BASIC_DR, &[opcode1, opcode2])
}

/// Sent once at startup, in this order.
fn probe_sequence() -> [(&'static str, Vec<u8>); 8] {
    [
        ("Supported? Basic DR", frame(BASIC_DR, &[])),
        ("Supported? Intermediate DR", frame(INTERMEDIATE_DR, &[])),
        ("Supported? Data-Link", frame(DATA_LINK, &[])),
        (
            "Query SGD max payload",
            frame(DATA_LINK, &[DL_MAX_PAYLOAD_QUERY, 0x00]),
        ),
        (
            "Outside comm status: good",
            basic_message(BASIC_OUTSIDE_COMM_STATUS, 0x01),
        ),
        ("Query operational state", basic_message(BASIC_OPSTATE_QUERY, 0)),
        ("GetInformation", frame(INTERMEDIATE_DR, &[0x01, 0x01])),
        ("GetCommodityRead", frame(INTERMEDIATE_DR, &[0x06, 0x00])),
    ]
}

/// Sent every keepalive period.
fn keepalive_sequence() -> [(&'static str, Vec<u8>); 3] {
    [
        (
            "Outside comm status: good",
            basic_message(BASIC_OUTSIDE_COMM_STATUS, 0x01),
        ),
        ("Query operational state", basic_message(BASIC_OPSTATE_QUERY, 0)),
        ("GetCommodityRead", frame(INTERMEDIATE_DR, &[0x06, 0x00])),
    ]
}

pub fn operational_state_name(state: u8) -> &'static str {
    match state {
        0 => "Idle Normal",
        1 => "Running Normal",
        2 => "Running Curtailed",
        3 => "Running Heightened",
        4 => "Idle Curtailed",
        5 => "SGD Error Condition",
        6 => "Idle Heightened",
        7 => "Cycling On",
        8 => "Cycling Off",
        9 => "Variable Following",
        10 => "Variable Not Following",
        11 => "Idle, Opted Out",
        12 => "Running, Opted Out",
        13 => "Running, Price Stream",
        14 => "Idle, Price Stream",
        _ => "reserved",
    }
}

fn link_nak_reason(code: u8) -> &'static str {
    match code {
        0x01 => "reserved",
        0x02 => "invalid byte",
        0x03 => "checksum error",
        0x04 => "reserved",
        0x05 => "message timing",
        0x06 => "unsupported message type",
        0x07 => "request not supported",
        _ => "unknown",
    }
}

fn app_nak_reason(code: u8) -> &'static str {
    match code {
        0x00 => "no reason given",
        0x01 => "opcode1 not supported",
        0x02 => "opcode2 invalid",
        0x03 => "busy",
        0x04 => "length invalid",
        0x05 => "customer override in effect",
        _ => "reserved",
    }
}

fn response_code_name(code: u8) -> &'static str {
    match code {
        0x00 => "success",
        0x01 => "command not implemented",
        0x02 => "bad value",
        0x03 => "command length error",
        0x04 => "response length error",
        0x05 => "busy",
        0x06 => "other error",
        0x07 => "customer override in effect",
        0x08 => "command not enabled",
        _ => "reserved",
    }
}

/// Formats bytes as space-separated hex (`08 01 00 00 7e cd`), like the capture tools.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framing::tests::hex as bytes;

    /// Real Commodity Read reply from the heating-cycle capture (2026-10-04 08:27:32).
    const COMMODITY_REPLY: &str = "08 02 00 2a 06 80 00 00 00 00 00 00 00 f2 00 00 00 00 00 00 \
        06 00 00 00 00 00 00 00 00 00 00 2e eb 07 00 00 00 00 00 00 00 00 00 00 10 6a 79 8c";

    /// Ticks from `from` to `to` in 10 ms steps (the firmware's loop rate), collecting what
    /// the session transmits and when.
    fn run(session: &mut Session, from: u64, to: u64) -> Vec<(u64, Vec<u8>)> {
        (from..=to)
            .step_by(10)
            .filter_map(|t| session.tick(t).map(|tx| (t, tx)))
            .collect()
    }

    #[test]
    fn acks_supported_query_after_link_delay() {
        let mut s = Session::passive(1);
        s.receive(&bytes("08 01 00 00 7e cd"), 0);
        assert_eq!(s.tick(50), None);
        assert_eq!(s.tick(60), Some(LINK_ACK.to_vec()));
        assert_eq!(run(&mut s, 70, 3_000), vec![]);
    }

    #[test]
    fn answers_max_payload_query_a_second_after_the_ack() {
        let mut s = Session::passive(1);
        s.receive(&bytes("08 03 00 02 18 00 ba 75"), 0);
        let sent = run(&mut s, 0, 1_300);
        let response = frame(DATA_LINK, &[0x19, 0x07]);
        assert_eq!(sent, vec![(60, LINK_ACK.to_vec()), (1_060, response)]);
        // Acknowledged, so it isn't retried.
        s.receive(&LINK_ACK, 1_080);
        assert_eq!(run(&mut s, 1_310, 5_000), vec![]);
    }

    #[test]
    fn repeated_query_does_not_queue_a_second_response() {
        let mut s = Session::passive(1);
        s.receive(&bytes("08 03 00 02 18 00 ba 75"), 0);
        s.receive(&bytes("08 03 00 02 18 00 ba 75"), 500);
        let responses: Vec<_> = run(&mut s, 0, 1_900)
            .into_iter()
            .filter(|(_, tx)| tx.len() > 2)
            .collect();
        assert_eq!(responses.len(), 1);
    }

    #[test]
    fn naks_unsupported_message_type() {
        let mut s = Session::passive(1);
        s.receive(&frame([0x08, 0x04], &[]), 0);
        assert_eq!(run(&mut s, 0, 100), vec![(60, vec![0x15, 0x06])]);
    }

    #[test]
    fn probe_starts_at_once_and_paces_on_acks() {
        let mut s = Session::new(0, 0, 1);
        assert_eq!(s.tick(0), Some(bytes("08 01 00 00 7e cd")));
        // Nothing more until it's acknowledged.
        assert_eq!(run(&mut s, 10, 200), vec![]);
        s.receive(&LINK_ACK, 200);
        assert_eq!(run(&mut s, 200, 1_190), vec![]);
        assert_eq!(s.tick(1_200), Some(bytes("08 02 00 00 7a d0")));
    }

    #[test]
    fn retries_three_times_then_gives_up() {
        let mut s = Session::new(0, 0, 1);
        let first = frame(BASIC_DR, &[]);
        let attempts = run(&mut s, 0, 20_000)
            .into_iter()
            .filter(|(_, tx)| *tx == first)
            .count();
        assert_eq!(attempts, 4);
        let gave_up = s.drain_events().into_iter().any(|e| {
            matches!(e, Event::NoAck { giving_up: true, label, .. } if label == "Supported? Basic DR")
        });
        assert!(gave_up);
    }

    #[test]
    fn keepalive_queries_state_and_commodities() {
        let mut s = Session::passive(1);
        s.keepalive = 10_000;
        s.next_keepalive = 10_000;
        let sent = run(&mut s, 0, 10_000);
        assert_eq!(sent, vec![(10_000, basic_message(BASIC_OUTSIDE_COMM_STATUS, 1))]);
    }

    #[test]
    fn keepalive_waits_for_the_probe_to_finish() {
        let mut s = Session::new(0, 1_000, 1);
        // The probe's 8 messages, each acknowledged at once.
        let mut sent = Vec::new();
        for t in (0..=20_000).step_by(10) {
            if let Some(tx) = s.tick(t) {
                sent.push(tx);
                s.receive(&LINK_ACK, t + 10);
            }
        }
        let status = basic_message(BASIC_OUTSIDE_COMM_STATUS, 1);
        let first_status = sent.iter().position(|tx| *tx == status).unwrap();
        let second_status = sent.iter().rposition(|tx| *tx == status).unwrap();
        // The probe's own status message is 5th; the first keepalive's comes after the
        // probe's 8 messages.
        assert_eq!(first_status, 4);
        assert!(sent[5..8].iter().all(|tx| *tx != status));
        assert!(second_status >= 8);
    }

    #[test]
    fn decodes_commodity_read_reply() {
        let mut s = Session::passive(1);
        s.receive(&bytes(COMMODITY_REPLY), 0);
        let records = s
            .drain_events()
            .into_iter()
            .find_map(|e| match e {
                Event::CommodityRead(r) => Some(r),
                _ => None,
            })
            .expect("commodity event");
        let get = |code| records.iter().find(|c| c.code == code).copied().unwrap();
        assert_eq!(get(commodity::ELECTRICITY_CONSUMED).rate, Some(242));
        assert_eq!(get(commodity::TOTAL_STORAGE_CAPACITY).cumulative, Some(12_011));
        assert_eq!(get(commodity::PRESENT_STORAGE_CAPACITY).cumulative, Some(4_202));
        assert_eq!(s.tick(60), Some(LINK_ACK.to_vec()));
    }

    #[test]
    fn decodes_opstate_and_device_info() {
        let mut s = Session::passive(1);
        s.receive(&frame(BASIC_DR, &[0x13, 0x01]), 0);
        s.receive(
            &bytes("08 02 00 10 01 81 00 41 00 0C 22 00 03 00 04 00 00 00 00 00 14 2E"),
            100,
        );
        let events = s.drain_events();
        assert!(events.contains(&Event::OpState(1)));
        assert!(events.contains(&Event::DeviceInfo(DeviceInfo {
            cta2045_version: "A".into(),
            vendor_id: 0x0C22,
            device_type: 0x0003,
            device_revision: 4,
            capability_bitmap: 0,
        })));
    }

    #[test]
    fn app_acks_customer_override() {
        let mut s = Session::passive(1);
        s.receive(&frame(BASIC_DR, &[0x11, 0x01]), 0);
        let sent = run(&mut s, 0, 2_000);
        assert_eq!(
            sent,
            vec![(60, LINK_ACK.to_vec()), (1_060, basic_message(BASIC_APP_ACK, 0x11))]
        );
    }
}
