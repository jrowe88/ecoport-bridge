//! Records waiting to be uploaded.
//!
//! Records stay here until the server acknowledges them, so a failed or lost upload just
//! sends the same records again (the server treats repeats as no-ops).
//!
//! When the buffer fills during a long outage it thins records out instead of dropping the
//! oldest: every other sample (and every other health record) in the oldest half of a group
//! goes. Each record remembers how often it has survived thinning (its level), so the buffer
//! becomes a staircase: the newest records at full resolution, then runs at 2x, 4x, 8x the
//! spacing going back in time. Thinning always works on the most crowded level, which keeps
//! the runs about the same length, so however long the outage the whole of it stays covered,
//! more coarsely the older it is. Events are never thinned.
//!
//! (Thinning the oldest half of the whole buffer each time would not do: the oldest records
//! would be halved on every pass and a multi-day outage would shrink to its first sample and
//! the last few hours.)

use std::collections::VecDeque;

use crate::record::{Record, RecordBody};

/// Capacity used by the firmware. At 15-second samples, one 5-minute health record and the
/// odd event that is about 4 hours before the first thinning. A 6-day outage then still has a
/// sample at least every hour or so, and the last half hour at full resolution.
///
/// A [`Record`] is 48 bytes on the ESP32-C6 (asserted in the firmware), so 1024 of them take
/// 48 KiB, allocated up front, plus 1 KiB of levels and the heap parts of events and health
/// records.
pub const DEFAULT_CAPACITY: usize = 1024;

/// Levels above this are counted as this one. Reaching it would take an outage of 2^31
/// samples, so it never matters in practice.
const MAX_LEVEL: u8 = 31;

/// A bounded queue of records, oldest first.
pub struct RecordBuffer {
    records: VecDeque<Record>,
    /// How many times each record in `records` has survived thinning. Always 0 for events.
    levels: VecDeque<u8>,
    capacity: usize,
}

impl RecordBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            records: VecDeque::with_capacity(capacity),
            levels: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Adds a record, making room first if the buffer is full: see [`Self::thin`]. If thinning
    /// frees nothing (only in a tiny buffer), drops the oldest sample or health record, or
    /// failing that (a buffer of nothing but events) the oldest event.
    pub fn push(&mut self, record: Record) {
        if self.capacity == 0 {
            return;
        }
        if self.records.len() >= self.capacity && self.thin() == 0 {
            let victim = self.records.iter().position(|r| !r.is_event()).unwrap_or(0);
            self.records.remove(victim);
            self.levels.remove(victim);
        }
        self.records.push_back(record);
        self.levels.push_back(0);
    }

    /// Takes the level holding the most samples and health records (the lowest such level on a
    /// tie), and in the oldest half of that level drops every other sample and every other
    /// health record, keeping the first of each. The survivors there move up a level. Returns
    /// how many records went.
    fn thin(&mut self) -> usize {
        let mut counts = [0usize; MAX_LEVEL as usize + 1];
        for (record, &level) in self.records.iter().zip(&self.levels) {
            if !record.is_event() {
                counts[usize::from(level)] += 1;
            }
        }
        let (level, &count) = counts
            .iter()
            .enumerate()
            .max_by_key(|&(level, &count)| (count, std::cmp::Reverse(level)))
            .expect("counts is not empty");
        let level = level as u8;

        let mut remaining = count.div_ceil(2);
        let mut drop_sample = false;
        let mut drop_health = false;
        let mut keep = Vec::with_capacity(self.records.len());
        for (record, record_level) in self.records.iter().zip(self.levels.iter_mut()) {
            if remaining == 0 || *record_level != level {
                keep.push(true);
                continue;
            }
            let toggle = match record.body {
                RecordBody::Sample { .. } => &mut drop_sample,
                RecordBody::Health(_) => &mut drop_health,
                RecordBody::Event(_) => {
                    keep.push(true);
                    continue;
                }
            };
            remaining -= 1;
            let kept = !*toggle;
            *toggle = !*toggle;
            if kept {
                *record_level = (level + 1).min(MAX_LEVEL);
            }
            keep.push(kept);
        }
        self.retain_by_index(|i| keep[i])
    }

    /// Keeps the records (and their levels) whose index passes `keep`. Returns how many went.
    fn retain_by_index(&mut self, keep: impl Fn(usize) -> bool) -> usize {
        let before = self.records.len();
        let mut i = 0;
        self.records.retain(|_| {
            i += 1;
            keep(i - 1)
        });
        let mut i = 0;
        self.levels.retain(|_| {
            i += 1;
            keep(i - 1)
        });
        before - self.records.len()
    }

    /// Copies of up to `max` of the oldest records. Nothing is removed until [`Self::ack`].
    pub fn batch(&self, max: usize) -> Vec<Record> {
        self.records.iter().take(max).cloned().collect()
    }

    /// Removes every record with `seq <= ack_seq`: the server has stored them. This is the only
    /// way records leave the buffer, apart from thinning when it is full.
    pub fn ack(&mut self, ack_seq: u32) {
        let keep: Vec<bool> = self.records.iter().map(|r| r.seq > ack_seq).collect();
        self.retain_by_index(|i| keep[i]);
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// True if any waiting record is an event (these are uploaded without waiting).
    pub fn contains_event(&self) -> bool {
        self.records.iter().any(Record::is_event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{EventKind, Health, HeaterReading, LinkStats, Record, RecordBody};

    fn sample(seq: u32) -> Record {
        Record {
            seq,
            uptime_ms: u64::from(seq),
            body: RecordBody::Sample {
                reading: HeaterReading {
                    op_state: 0,
                    electricity_rate_w: 0,
                    electricity_cumulative_wh: 0,
                    total_storage_capacity_wh: 0,
                    present_energy_take_wh: 0,
                },
                link: LinkStats {
                    ok: true,
                    retries: 0,
                    naks: 0,
                },
            },
        }
    }

    fn event(seq: u32) -> Record {
        Record {
            seq,
            uptime_ms: u64::from(seq),
            body: RecordBody::Event(EventKind::TimeSynced),
        }
    }

    fn health(seq: u32) -> Record {
        Record {
            seq,
            uptime_ms: u64::from(seq),
            body: RecordBody::Health(Box::new(Health {
                rssi_dbm: None,
                free_heap_bytes: 0,
                buffer_depth: 0,
                reset_reason: String::new(),
                upload: Default::default(),
            })),
        }
    }

    fn seqs(buffer: &RecordBuffer) -> Vec<u32> {
        buffer.batch(usize::MAX).iter().map(|r| r.seq).collect()
    }

    #[test]
    fn batch_is_oldest_first_and_limited() {
        let mut buf = RecordBuffer::new(10);
        for seq in 1..=5 {
            buf.push(sample(seq));
        }

        assert_eq!(
            buf.batch(3).iter().map(|r| r.seq).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn ack_removes_up_to_ack_seq_only() {
        let mut buf = RecordBuffer::new(10);
        for seq in 3..=8 {
            buf.push(sample(seq));
        }

        buf.ack(5);
        assert_eq!(seqs(&buf), [6, 7, 8]);

        buf.ack(2);
        assert_eq!(seqs(&buf), [6, 7, 8]);
    }

    #[test]
    fn full_buffer_thins_oldest_half() {
        let mut buf = RecordBuffer::new(8);
        for seq in 1..=8 {
            buf.push(sample(seq));
        }

        buf.push(sample(9));

        // The oldest half was 1-4: every other one goes, keeping the first.
        assert_eq!(seqs(&buf), [1, 3, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn thinning_never_drops_events() {
        let mut buf = RecordBuffer::new(8);
        buf.push(sample(1));
        buf.push(event(2));
        buf.push(sample(3));
        buf.push(event(4));
        for seq in 5..=8 {
            buf.push(sample(seq));
        }

        buf.push(sample(9));

        assert_eq!(seqs(&buf), [1, 2, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn thinning_alternates_samples_and_health_separately() {
        let mut buf = RecordBuffer::new(8);
        buf.push(health(1));
        buf.push(sample(2));
        buf.push(health(3));
        buf.push(sample(4));
        for seq in 5..=8 {
            buf.push(sample(seq));
        }

        buf.push(sample(9));

        // The first health record and the first sample both survive.
        assert_eq!(seqs(&buf), [1, 2, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn full_small_buffer_drops_oldest_sample_not_event() {
        // Too small for thinning to free anything: the oldest sample goes instead.
        let mut buf = RecordBuffer::new(3);
        buf.push(event(1));
        buf.push(sample(2));
        buf.push(sample(3));

        buf.push(sample(4));

        assert_eq!(seqs(&buf), [1, 3, 4]);
        assert_eq!(buf.len(), 3);
    }

    #[test]
    fn long_outage_keeps_coarse_record_of_whole_period() {
        // About three days of 15-second samples with nothing uploaded, an event every 1000.
        let mut buf = RecordBuffer::new(DEFAULT_CAPACITY);
        let last = 17_280;
        for seq in 1..=last {
            buf.push(if seq % 1000 == 0 {
                event(seq)
            } else {
                sample(seq)
            });
            assert!(buf.len() <= DEFAULT_CAPACITY);
        }

        let kept = seqs(&buf);
        // The start of the outage, every event and the newest records all survive.
        assert_eq!(kept[0], 1);
        for seq in (1000..=last).step_by(1000) {
            assert!(kept.contains(&seq), "event {seq} dropped");
        }
        assert_eq!(
            kept[kept.len() - 100..],
            (last - 99..=last).collect::<Vec<_>>()[..]
        );
        // Every twelfth of the outage (6 hours) still has records, and no gap is wider than
        // 64 samples (16 minutes).
        let slices: std::collections::BTreeSet<u32> =
            kept.iter().map(|&s| (s - 1) * 12 / last).collect();
        assert_eq!(slices.len(), 12);
        let widest = kept.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        assert!(widest <= 64, "widest gap {widest}");
    }

    #[test]
    fn all_events_buffer_drops_oldest_event() {
        let mut buf = RecordBuffer::new(3);
        for seq in 1..=4 {
            buf.push(event(seq));
        }

        assert_eq!(seqs(&buf), [2, 3, 4]);
    }

    #[test]
    fn failed_upload_keeps_records() {
        let mut buf = RecordBuffer::new(DEFAULT_CAPACITY);
        for seq in 1..=4 {
            buf.push(sample(seq));
        }

        let batch = buf.batch(100);
        assert_eq!(batch.len(), 4);
        // The upload fails, so nothing is acknowledged and nothing leaves.
        assert_eq!(buf.len(), 4);
        assert_eq!(seqs(&buf), [1, 2, 3, 4]);
    }

    #[test]
    fn only_ack_removes_records_below_capacity() {
        let mut buf = RecordBuffer::new(DEFAULT_CAPACITY);
        for seq in 1..=DEFAULT_CAPACITY as u32 {
            buf.push(sample(seq));
        }
        // Full, but nothing has been thinned yet: that waits for the next push.
        assert_eq!(buf.len(), DEFAULT_CAPACITY);
        assert_eq!(seqs(&buf)[0], 1);

        buf.ack(10);
        assert_eq!(buf.len(), DEFAULT_CAPACITY - 10);
        assert_eq!(seqs(&buf)[0], 11);
    }

    #[test]
    fn reports_waiting_events() {
        let mut buf = RecordBuffer::new(10);
        assert!(buf.is_empty());
        buf.push(sample(1));
        assert!(!buf.contains_event());
        buf.push(event(2));
        assert!(buf.contains_event());
        buf.ack(2);
        assert!(!buf.contains_event());
        assert!(buf.is_empty());
    }
}
