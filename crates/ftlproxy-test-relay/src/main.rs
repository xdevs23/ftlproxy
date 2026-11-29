// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod hello_releases;
mod test_relay_error;

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser};
use ftlproxy_backend::{HelloReplies, Immediate};
use ftlproxy_exec_held::Held;
use ftlproxy_executor::{Executor, InProcessExecutor};
use ftlproxy_relay::{Hooks, Options};
use ftlproxy_report::print_failure;

use hello_releases::HelloReleases;
use test_relay_error::TestRelayError;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(flatten)]
    options: Options,
    #[command(flatten)]
    test: TestOptions,
}

#[derive(Args)]
struct TestOptions {
    /// Delays the replies to Hello, for tests of the guest: each datagram with a byte in it on a
    /// new unix socket at this path releases one reply.
    #[arg(long)]
    delay_hello: Option<PathBuf>,
    /// Delays each call of the guest with this ioctl number until the peer on `--hold-socket`
    /// releases it, for tests that stop the VM while a call is in flight. Can be given more than
    /// once.
    #[arg(long, requires = "hold_socket")]
    hold_call: Vec<u32>,
    /// The listening unix socket of the peer that releases the delayed calls.
    #[arg(long, requires = "hold_call")]
    hold_socket: Option<PathBuf>,
}

struct TestHooks<'o> {
    test: &'o TestOptions,
    hello: Arc<dyn HelloReplies>,
}

impl Hooks for TestHooks<'_> {
    type Error = TestRelayError;

    fn hello_replies(&self) -> Arc<dyn HelloReplies> {
        self.hello.clone()
    }

    fn executor<E: Executor + 'static>(
        &self,
        executor: E,
    ) -> Result<Arc<dyn Executor>, TestRelayError> {
        self.hold(executor)
    }

    fn in_process_executor<E: InProcessExecutor + 'static>(
        &self,
        executor: E,
    ) -> Result<Arc<dyn InProcessExecutor>, TestRelayError> {
        self.hold(executor)
    }
}

impl TestHooks<'_> {
    fn hold<E, D>(&self, executor: E) -> Result<Arc<D>, TestRelayError>
    where
        E: Executor + IntoDeviceExecutor<D>,
        Held<E>: IntoDeviceExecutor<D>,
        D: ?Sized,
    {
        let Some(socket) = &self.test.hold_socket else {
            return Ok(executor.into_device_executor());
        };
        let peer =
            UnixStream::connect(socket).map_err(|error| TestRelayError::ConnectHoldPeer {
                socket: socket.clone(),
                error,
            })?;
        let held = Held::new(executor, &self.test.hold_call, peer)
            .map_err(TestRelayError::DuplicateHoldPeer)?;
        Ok(held.into_device_executor())
    }
}

trait IntoDeviceExecutor<D: ?Sized> {
    fn into_device_executor(self) -> Arc<D>;
}

impl<E: Executor + 'static> IntoDeviceExecutor<dyn Executor> for E {
    fn into_device_executor(self) -> Arc<dyn Executor> {
        Arc::new(self)
    }
}

impl<E: InProcessExecutor + 'static> IntoDeviceExecutor<dyn InProcessExecutor> for E {
    fn into_device_executor(self) -> Arc<dyn InProcessExecutor> {
        Arc::new(self)
    }
}

fn main() -> ExitCode {
    let Cli { options, test } = Cli::parse();
    relay(&options, &test).unwrap_or_else(|error| {
        print_failure("ftlproxy-test-relay", &error);
        ExitCode::FAILURE
    })
}

fn relay(options: &Options, test: &TestOptions) -> Result<ExitCode, TestRelayError> {
    let Some(path) = &test.delay_hello else {
        let hooks = TestHooks {
            test,
            hello: Arc::new(Immediate),
        };
        return Ok(ftlproxy_relay::run(options, &hooks));
    };
    let releases = HelloReleases::bind(path)?;
    let hooks = TestHooks {
        test,
        hello: releases.delay(),
    };
    releases.pass_during(|| ftlproxy_relay::run(options, &hooks))
}
