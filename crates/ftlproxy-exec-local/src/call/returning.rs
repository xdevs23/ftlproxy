// SPDX-License-Identifier: GPL-3.0-only

/// A buffer of a call that the callee writes and the call returns.
pub(super) struct Returning {
    pub(super) buffer: Vec<u8>,
    /// The structs that the caller sent in the buffer, with the names of the caller, if the buffer
    /// is an array that the callee also reads.
    pub(super) sent: Option<Vec<u8>>,
}
