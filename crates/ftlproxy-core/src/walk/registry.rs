// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::convert::Infallible;

use ftlproxy_uapi::{ioc_nr, ioc_size};
use zerocopy::{FromBytes, IntoBytes};

use super::{
    Completion, Dir, Field, Link, RecordList, Report, Rule, SubmittedWork, Syncs, Visitor, Walk,
};

/// What a call does: the number of its ioctl, and the sub-operation it selects if the ioctl has
/// several.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation {
    /// The ioctl number.
    pub nr: u32,
    /// The sub-operation, from [`Walk::selector`].
    pub selector: Option<u32>,
}

/// Why the walk of the argument bytes of a call stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError<E> {
    /// The bytes are not the argument struct: they have another length than its size.
    Size {
        /// The size of the struct.
        expected: usize,
        /// The length of the bytes.
        got: usize,
    },
    /// The visitor stopped the walk.
    Visitor(E),
}

impl<E> WalkError<E> {
    /// The error of the visitor, or `size` for bytes of another length than the struct.
    pub fn or_size(self, size: E) -> E {
        match self {
            WalkError::Size { .. } => size,
            WalkError::Visitor(error) => error,
        }
    }
}

/// The ioctls of a driver that cross to the host, each with the walk of its argument struct.
pub trait Registry {
    /// The ioctl with the number `nr`, with its walk run by visitors of type `V`, if it is
    /// registered.
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>>;

    /// What the call of ioctl `nr` with the argument bytes `args` does, if `nr` is registered.
    fn operation(&self, nr: u32, args: &[u8]) -> Option<Operation> {
        self.ioctl::<Infallible>(nr)
            .map(|ioctl| ioctl.operation(args))
    }

    /// The sub-operation that the call of ioctl `nr` with the argument bytes `args` selects, if
    /// `nr` is registered and its walk has one.
    fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
        self.operation(nr, args)
            .and_then(|operation| operation.selector)
    }

    /// How the work of the implicit VM that every open DRM file of the driver owns completes,
    /// for a driver whose queues and binds use that VM: `None` for a driver whose files have VMs
    /// that ioctls create only. A file whose driver has none refuses every call that names it.
    fn file_vm(&self) -> Option<Completion> {
        None
    }
}

impl Visitor for Infallible {
    type Error = Infallible;

    fn returned<W: Walk>(&mut self, _: &mut W::Struct) -> Result<(), Infallible> {
        match *self {}
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Infallible> {
        match *self {}
    }

    fn deadline(&mut self, _: &mut u64) -> Result<(), Infallible> {
        match *self {}
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Infallible> {
        match *self {}
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Infallible> {
        match *self {}
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Infallible> {
        match *self {}
    }

    fn reported_out(&mut self, _: &mut u64, _: &mut u32, _: Report) -> Result<(), Infallible> {
        match *self {}
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Infallible> {
        match *self {}
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Infallible> {
        match *self {}
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Infallible> {
        match *self {}
    }

    fn syncs<S: Syncs>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Infallible> {
        match *self {}
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Infallible> {
        match *self {}
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Infallible> {
        match *self {}
    }
}

/// A registered ioctl, with its walk run by visitors of type `V`.
pub struct Ioctl<V: Visitor> {
    /// The command, which encodes the number of the ioctl and the size of its argument struct.
    pub cmd: u32,
    walk: WalkArgs<V>,
    select: fn(&[u8]) -> Option<u32>,
}

type WalkArgs<V> = fn(&mut [u8], &mut V) -> Result<(), WalkError<<V as Visitor>::Error>>;

impl<V: Visitor> Ioctl<V> {
    /// The ioctl of the command `CMD`, whose argument struct `W` walks. A struct of another size
    /// than the one `CMD` encodes does not compile.
    #[must_use]
    pub const fn new<W: Walk, const CMD: u32>() -> Ioctl<V> {
        const { assert!(size_of::<W::Struct>() == ioc_size(CMD)) };
        Ioctl {
            cmd: CMD,
            walk: walk_args::<W, V>,
            select: select::<W>,
        }
    }

    /// The number of the ioctl.
    #[must_use]
    pub const fn nr(&self) -> u32 {
        ioc_nr(self.cmd)
    }

    /// What the call with the argument bytes `args` does. Bytes of another length than the struct
    /// select nothing.
    #[must_use]
    pub fn operation(&self, args: &[u8]) -> Operation {
        Operation {
            nr: self.nr(),
            selector: (self.select)(args),
        }
    }

    /// # Errors
    ///
    /// Fails when `args` has another length than the struct, or with the error of the visitor.
    pub fn walk(&self, args: &mut [u8], v: &mut V) -> Result<(), WalkError<V::Error>> {
        (self.walk)(args, v)
    }
}

fn select<W: Walk>(args: &[u8]) -> Option<u32> {
    W::selector(&W::Struct::read_from_bytes(args).ok()?)
}

fn walk_args<W: Walk, V: Visitor>(args: &mut [u8], v: &mut V) -> Result<(), WalkError<V::Error>> {
    let Ok(mut s) = W::Struct::read_from_bytes(args) else {
        return Err(WalkError::Size {
            expected: size_of::<W::Struct>(),
            got: args.len(),
        });
    };
    v.args::<W>(&mut s).map_err(WalkError::Visitor)?;
    args.copy_from_slice(s.as_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use ftlproxy_uapi::drm::{_IOC_NRSHIFT, _IOC_SIZESHIFT};
    use zerocopy::{FromBytes, Immutable, IntoBytes};

    use super::super::recorder::{Recorder, Seen};
    use super::*;

    const TOY_SIZE: u32 = 24;
    const _: () = assert!(size_of::<Toy>() == TOY_SIZE as usize);

    const TOY_CMD: u32 = (0x40 << _IOC_NRSHIFT) | (TOY_SIZE << _IOC_SIZESHIFT);

    #[derive(FromBytes, IntoBytes, Immutable, Default)]
    #[repr(C)]
    struct Inner {
        value: u32,
    }

    #[derive(FromBytes, IntoBytes, Immutable, Default)]
    #[repr(C)]
    struct Toy {
        count: u32,
        inner: Inner,
        data: u64,
        handle: u32,
        pad: u32,
    }

    struct InnerWalk;

    impl Walk for InnerWalk {
        type Struct = Inner;

        fn walk<V: Visitor>(s: &mut Inner, v: &mut V) -> Result<(), V::Error> {
            v.scalar(&mut s.value)
        }
    }

    struct ToyWalk;

    impl Walk for ToyWalk {
        type Struct = Toy;

        fn walk<V: Visitor>(s: &mut Toy, v: &mut V) -> Result<(), V::Error> {
            v.scalar(&mut s.count)?;
            v.inline::<InnerWalk>(&mut s.inner)?;
            v.blob(&mut s.data, s.count, Dir::Out)?;
            v.scalar(&mut s.handle)?;
            v.reserved(&s.pad)
        }
    }

    fn toy_bytes() -> Vec<u8> {
        let toy = Toy {
            count: 2,
            inner: Inner { value: 7 },
            data: 0x1000,
            handle: 5,
            pad: 0,
        };
        toy.as_bytes().to_vec()
    }

    #[test]
    fn a_walk_visits_every_field_in_order_and_stores_the_struct_back() {
        let ioctl = Ioctl::<Recorder>::new::<ToyWalk, TOY_CMD>();
        assert_eq!(ioctl.nr(), 0x40);
        let mut args = toy_bytes();
        let mut recorder = Recorder::default();
        ioctl.walk(&mut args, &mut recorder).unwrap();
        assert_eq!(
            recorder.0,
            [
                Seen::Scalar(2),
                Seen::Scalar(7),
                Seen::Blob(0x1000, 2, Dir::Out),
                Seen::Scalar(5),
                Seen::Reserved,
            ]
        );
        let toy = Toy::read_from_bytes(&args).unwrap();
        assert_eq!((toy.count, toy.data), (2, 0));
    }

    #[test]
    fn arguments_of_another_size_are_no_struct() {
        let ioctl = Ioctl::<Recorder>::new::<ToyWalk, TOY_CMD>();
        let mut args = toy_bytes();
        args.truncate(args.len() - 1);
        let before = args.clone();
        let mut recorder = Recorder::default();
        assert_eq!(
            ioctl.walk(&mut args, &mut recorder),
            Err(WalkError::Size {
                expected: size_of::<Toy>(),
                got: size_of::<Toy>() - 1
            })
        );
        assert_eq!(recorder.0, []);
        assert_eq!(args, before);
    }
}
