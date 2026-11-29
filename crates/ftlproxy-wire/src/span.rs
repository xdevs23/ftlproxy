// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Spans of offsets, such as the bytes of an object that a transfer moves.

use core::ops::{Add, Range as Span, Rem, Sub};

/// `span` cut at every multiple of `step`.
pub fn cut_at_multiples<T>(span: Span<T>, step: T) -> impl Iterator<Item = Span<T>>
where
    T: Copy + Ord + Add<Output = T> + Sub<Output = T> + Rem<Output = T>,
{
    let mut at = span.start;
    core::iter::from_fn(move || {
        (at < span.end).then(|| {
            let end = at + (span.end - at).min(step - at % step);
            let piece = at..end;
            at = end;
            piece
        })
    })
}

#[cfg(test)]
mod tests;
