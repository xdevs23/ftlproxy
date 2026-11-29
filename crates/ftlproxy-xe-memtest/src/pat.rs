// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;

use ftlproxy_uapi_xe::DRM_XE_DEVICE_QUERY_GT_LIST;
use ftlproxy_xe_host::query;

use crate::error::MemtestError;

pub(crate) fn pat_index(file: &File, pat_override: Option<u16>) -> Result<u16, MemtestError> {
    match pat_override {
        Some(index) => Ok(index),
        None => coherent_pat(file),
    }
}

fn coherent_pat(file: &File) -> Result<u16, MemtestError> {
    let data = crate::query(file, DRM_XE_DEVICE_QUERY_GT_LIST)?;
    query::coherent_pat(&data).map_err(MemtestError::PatIndexUnknown)
}
