// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use ftlproxy_core::EngineClass;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "counters", rename_all = "snake_case")]
pub enum EngineCounters {
    Read {
        #[serde(rename = "engines", deserialize_with = "read_counter_list")]
        counters: Vec<BusyCounter>,
    },
    Unread {
        step: FdinfoStep,
        errno: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FdinfoStep {
    Open,
    Read,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusyCounter {
    pub engine: CountedEngine,
    pub unit: BusyUnit,
    pub value: BusyValue,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CounterListAsWritten {
    WithUnits(Vec<BusyCounter>),
    BeforeUnits(Vec<CounterBeforeUnits>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterBeforeUnits {
    engine: CountedEngine,
    cycles: BusyValue,
}

impl From<CounterBeforeUnits> for BusyCounter {
    fn from(counter: CounterBeforeUnits) -> BusyCounter {
        BusyCounter {
            engine: counter.engine,
            unit: BusyUnit::Cycles,
            value: counter.cycles,
        }
    }
}

fn read_counter_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<BusyCounter>, D::Error> {
    Ok(match CounterListAsWritten::deserialize(deserializer)? {
        CounterListAsWritten::WithUnits(counters) => counters,
        CounterListAsWritten::BeforeUnits(counters) => {
            counters.into_iter().map(BusyCounter::from).collect()
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyUnit {
    Cycles,
    Nanoseconds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyValue {
    Counted(u64),
    NotANumber,
    ListedTwice,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountedEngine {
    Class(CountedClass),
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EngineClass", into = "EngineClass")]
pub enum CountedClass {
    Render,
    Copy,
    VideoDecode,
    VideoEnhance,
    Compute,
}

impl TryFrom<EngineClass> for CountedClass {
    type Error = UncountedClass;

    fn try_from(class: EngineClass) -> Result<Self, UncountedClass> {
        match class {
            EngineClass::Render => Ok(CountedClass::Render),
            EngineClass::Copy => Ok(CountedClass::Copy),
            EngineClass::VideoDecode => Ok(CountedClass::VideoDecode),
            EngineClass::VideoEnhance => Ok(CountedClass::VideoEnhance),
            EngineClass::Compute => Ok(CountedClass::Compute),
            EngineClass::VmBind | EngineClass::Unknown(_) => Err(UncountedClass(class)),
        }
    }
}

impl From<CountedClass> for EngineClass {
    fn from(class: CountedClass) -> EngineClass {
        match class {
            CountedClass::Render => EngineClass::Render,
            CountedClass::Copy => EngineClass::Copy,
            CountedClass::VideoDecode => EngineClass::VideoDecode,
            CountedClass::VideoEnhance => EngineClass::VideoEnhance,
            CountedClass::Compute => EngineClass::Compute,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UncountedClass(pub EngineClass);

impl fmt::Display for UncountedClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the engine class {:?} is one that no counter of a driver reports, so no run can show \
             it busy",
            self.0
        )
    }
}

impl std::error::Error for UncountedClass {}
