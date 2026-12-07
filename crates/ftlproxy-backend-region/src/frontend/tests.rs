// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Errno, SessionObject};

use crate::fake::Seen;
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::{Queues, Region, Reset, Run};

#[derive(Default)]
struct Restarting(AtomicU64);

impl Queues for Restarting {
    fn release(&self, object: SessionObject) {
        never(object);
    }

    fn wait_running(&self) -> Result<Run, Errno> {
        Ok(Run(self.0.fetch_add(1, Ordering::Relaxed)))
    }
}

#[test]
fn an_unmap_refused_while_the_device_stopped_goes_again_until_the_frontend_takes_it() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.refuse_next(2);
    let restarting = Restarting::default();
    setup.region.unmap(0, object(1, 1), &restarting);
    assert_eq!(
        restarting.0.into_inner(),
        3,
        "a wait before the unmap and after each refusal"
    );
    assert_eq!(setup.failures(), 0);
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(0),
        "free"
    );
    let order = [
        Seen::Map(0, PAGE.get()),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn a_map_refused_while_the_device_stopped_goes_again() {
    let setup = Setup::new(PAGE.get());
    let [file] = files();
    setup.fake.refuse_next(1);
    let mapped = setup.region.map(
        0,
        EXECUTOR,
        object(1, 1),
        &source(&file, PAGE.get()),
        &Restarting::default(),
    );
    assert_eq!(mapped, Ok(0));
    assert_eq!(setup.failures(), 0);
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
}

struct Stopped {
    waiting: Mutex<Sender<()>>,
    run: Mutex<Receiver<()>>,
}

impl Queues for Stopped {
    fn release(&self, object: SessionObject) {
        never(object);
    }

    fn wait_running(&self) -> Result<Run, Errno> {
        lock(&self.waiting).send(()).unwrap();
        lock(&self.run).recv().unwrap();
        Ok(Run(0))
    }
}

#[test]
fn a_message_waits_until_the_frontend_runs_the_device() {
    let setup = &Setup::new(PAGE.get());
    let [file] = files();
    let (waiting, waits) = mpsc::channel();
    let (run, runs) = mpsc::channel();
    let stopped = Stopped {
        waiting: Mutex::new(waiting),
        run: Mutex::new(runs),
    };
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            let stopped = stopped;
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 1),
                &source(&file, PAGE.get()),
                &stopped,
            )
        });
        waits.recv().expect("the map waits for the device");
        assert_eq!(setup.fake.seen(), [], "nothing goes to a stopped device");
        run.send(()).unwrap();
        assert_eq!(mapping.join().unwrap(), Ok(0));
    });
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
}

struct Resetting<'a>(&'a Region, u64);

impl Queues for Resetting<'_> {
    fn release(&self, object: SessionObject) {
        never(object);
    }

    fn wait_running(&self) -> Result<Run, Errno> {
        self.0.reset(self.1, Reset::DeviceReset);
        Err(Errno::ECANCELED)
    }
}

#[test]
fn a_message_that_waits_through_a_reset_is_not_sent() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 3] = files();
    let resetting = Resetting(&setup.region, 1);
    let unsent = setup.region.map(
        0,
        EXECUTOR,
        object(1, 1),
        &source(&files[0], PAGE.get()),
        &resetting,
    );
    assert_eq!(unsent, Err(Errno::ECANCELED));
    assert_eq!(
        setup.map_in(1, object(2, 2), &files[1], PAGE.get()),
        Ok(0),
        "free"
    );
    setup
        .region
        .unmap(1, object(2, 2), &Resetting(&setup.region, 2));
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
    assert_eq!(setup.map_in(2, object(3, 3), &files[2], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())],
        "the next mapping removes the one whose unmap was not sent"
    );
}
