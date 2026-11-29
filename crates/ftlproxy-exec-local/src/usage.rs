// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::path::Path;

use ftlproxy_log::{BusyCounter, BusyUnit, BusyValue, CountedEngine, EngineCounters, FdinfoStep};

// Linux 7.2.9, Documentation/gpu/drm-usage-stats.rst, "File format specification" and
// "Utilization", checked 2026-10-30.
const CYCLES: &[u8] = b"drm-cycles-";

const NANOSECONDS: &[u8] = b"drm-engine-";

const CAPACITY: &[u8] = b"capacity-";

pub(crate) fn engine_counters(
    file: &File,
    counted_engine: impl Fn(&str) -> CountedEngine,
) -> EngineCounters {
    let fdinfo = format!("/proc/self/fdinfo/{}", file.as_raw_fd());
    engine_counters_at(Path::new(&fdinfo), counted_engine)
}

fn engine_counters_at(
    fdinfo: &Path,
    counted_engine: impl Fn(&str) -> CountedEngine,
) -> EngineCounters {
    let read = File::open(fdinfo)
        .map_err(|error| (FdinfoStep::Open, error))
        .and_then(|info| {
            let counters = read_busy_counters(BufReader::new(info), counted_engine);
            counters.map_err(|error| (FdinfoStep::Read, error))
        });
    match read {
        Ok(counters) => EngineCounters::Read { counters },
        Err((step, error)) => EngineCounters::Unread {
            step,
            errno: error.raw_os_error().map(i32::unsigned_abs),
        },
    }
}

fn read_busy_counters(
    fdinfo: impl BufRead,
    counted_engine: impl Fn(&str) -> CountedEngine,
) -> io::Result<Vec<BusyCounter>> {
    let mut counters: Vec<BusyCounter> = Vec::new();
    for line in fdinfo.split(b'\n') {
        let line = line?;
        let Some((key, value)) = split_at_colon(&line) else {
            continue;
        };
        let Some((unit, name)) = busy_key(key) else {
            continue;
        };
        let engine = counted_engine(&String::from_utf8_lossy(name));
        let value = busy_value(unit, value);
        match (counters.iter_mut()).find(|counted| counted.engine == engine && counted.unit == unit)
        {
            Some(twice) => twice.value = BusyValue::ListedTwice,
            None => counters.push(BusyCounter {
                engine,
                unit,
                value,
            }),
        }
    }
    Ok(counters)
}

fn busy_key(key: &[u8]) -> Option<(BusyUnit, &[u8])> {
    match (key.strip_prefix(CYCLES), key.strip_prefix(NANOSECONDS)) {
        (Some(name), _) => Some((BusyUnit::Cycles, name)),
        (None, Some(name)) if !name.starts_with(CAPACITY) => Some((BusyUnit::Nanoseconds, name)),
        _ => None,
    }
}

fn busy_value(unit: BusyUnit, value: &[u8]) -> BusyValue {
    let value = std::str::from_utf8(value).ok().map(str::trim);
    let number = match unit {
        BusyUnit::Cycles => value,
        BusyUnit::Nanoseconds => value.and_then(|value| value.strip_suffix(" ns")),
    };
    (number.and_then(|number| number.parse().ok()))
        .map_or(BusyValue::NotANumber, BusyValue::Counted)
}

fn split_at_colon(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = line.iter().position(|&byte| byte == b':')?;
    Some((&line[..colon], &line[colon + 1..]))
}

#[cfg(test)]
mod tests;
