//! Where a viewer watched from, and when several of their streams ran at once.

use std::collections::{BTreeSet, HashMap};

use crate::db::queries::is_lan_ip;
use crate::models::{ConcurrentStreams, IpHistoryRow, PlaybackSession};

/// Shorter overlaps are usually one episode handing over to the next.
const MIN_OVERLAP_SECS: i64 = 60;
/// Overlaps closer together than this are one occasion.
const MERGE_GAP_SECS: i64 = 300;
/// The same title starting this close together on one address was recorded by two sources.
const DUPLICATE_SECS: i64 = 120;

fn address(s: &PlaybackSession) -> Option<&str> {
    s.ip_address
        .as_deref()
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
}

fn same_play(a: &PlaybackSession, b: &PlaybackSession) -> bool {
    (a.started_at - b.started_at).num_seconds().abs() <= DUPLICATE_SECS
        && a.item_name.eq_ignore_ascii_case(&b.item_name)
        && a.series_name == b.series_name
        && match (address(a), address(b)) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

/// Times when at least two streams overlapped, newest first.
pub(crate) fn concurrent_streams(sessions: &[PlaybackSession]) -> Vec<ConcurrentStreams> {
    let mut plays: Vec<&PlaybackSession> = Vec::new();
    let mut ordered: Vec<_> = sessions.iter().filter(|s| !s.is_estimated()).collect();
    ordered.sort_by_key(|s| s.started_at);
    for s in ordered {
        let copy = plays
            .iter()
            .rev()
            .take_while(|p| (s.started_at - p.started_at).num_seconds() <= DUPLICATE_SECS)
            .any(|p| same_play(p, s));
        if !copy {
            plays.push(s);
        }
    }

    // Ending every stream a little early drops overlaps shorter than the minimum.
    let mut changes = Vec::new();
    for (index, s) in plays.iter().enumerate() {
        let (start, end) = (
            s.started_at.timestamp(),
            s.ended_at.timestamp() - MIN_OVERLAP_SECS,
        );
        if end > start {
            changes.push((start, true, index));
            changes.push((end, false, index));
        }
    }
    changes.sort_unstable();

    struct Overlap {
        start: i64,
        end: i64,
        peak: usize,
        plays: BTreeSet<usize>,
    }
    let mut active = BTreeSet::new();
    let mut open: Option<Overlap> = None;
    let mut found: Vec<Overlap> = Vec::new();
    for (at, starts, index) in changes {
        if starts {
            active.insert(index);
            if active.len() > 1 {
                let overlap = open.get_or_insert_with(|| match found.last() {
                    Some(last) if at - last.end <= MERGE_GAP_SECS => found.pop().unwrap(),
                    _ => Overlap {
                        start: at,
                        end: at,
                        peak: 0,
                        plays: BTreeSet::new(),
                    },
                });
                overlap.peak = overlap.peak.max(active.len());
                overlap.plays.extend(&active);
            }
        } else {
            active.remove(&index);
            if active.len() < 2
                && let Some(mut overlap) = open.take()
            {
                overlap.end = at + MIN_OVERLAP_SECS;
                found.push(overlap);
            }
        }
    }

    found
        .into_iter()
        .rev()
        .map(|overlap| {
            let streams: Vec<PlaybackSession> =
                overlap.plays.iter().map(|&i| plays[i].clone()).collect();
            let addresses: BTreeSet<&str> = streams.iter().filter_map(address).collect();
            ConcurrentStreams {
                started_at: chrono::DateTime::from_timestamp(overlap.start, 0).unwrap_or_default(),
                ended_at: chrono::DateTime::from_timestamp(overlap.end, 0).unwrap_or_default(),
                peak: overlap.peak as i64,
                distinct_ips: addresses.len() as i64,
                streams,
            }
        })
        .collect()
}

/// One row per address, most recently used first.
pub(crate) fn ip_history(
    sessions: &[PlaybackSession],
    concurrent: &[ConcurrentStreams],
) -> Vec<IpHistoryRow> {
    let mut rows: HashMap<Option<&str>, (IpHistoryRow, HashMap<&str, i64>)> = HashMap::new();
    for s in sessions {
        let ip = address(s);
        let (row, devices) = rows.entry(ip).or_insert_with(|| {
            (
                IpHistoryRow {
                    ip_address: ip.map(ToOwned::to_owned),
                    is_lan: is_lan_ip(ip),
                    first_seen: s.started_at,
                    last_seen: s.ended_at,
                    play_count: 0,
                    total_watch_secs: 0,
                    devices: Vec::new(),
                    concurrent_count: 0,
                },
                HashMap::new(),
            )
        });
        row.first_seen = row.first_seen.min(s.started_at);
        row.last_seen = row.last_seen.max(s.ended_at);
        row.play_count += 1;
        row.total_watch_secs += s.duration_secs;
        *devices.entry(s.device_name.as_str()).or_insert(0) += 1;
    }
    for overlap in concurrent {
        let used: BTreeSet<Option<&str>> = overlap.streams.iter().map(address).collect();
        for ip in used {
            if let Some((row, _)) = rows.get_mut(&ip) {
                row.concurrent_count += 1;
            }
        }
    }
    let mut out: Vec<IpHistoryRow> = rows
        .into_values()
        .map(|(mut row, devices)| {
            let mut devices: Vec<_> = devices.into_iter().collect();
            devices.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            row.devices = devices.into_iter().map(|(d, _)| d.to_owned()).collect();
            row
        })
        .collect();
    out.sort_by(|a, b| {
        b.ip_address
            .is_some()
            .cmp(&a.ip_address.is_some())
            .then(b.last_seen.cmp(&a.last_seen))
            .then(a.ip_address.cmp(&b.ip_address))
    });
    out
}
