// SPDX-License-Identifier: GPL-2.0-only

/// A table of functions that the kernel reads from a static, which nothing writes.
#[repr(transparent)]
pub(crate) struct StaticOps<T>(pub(crate) T);

// SAFETY: the table is never written.
unsafe impl<T> Sync for StaticOps<T> {}
