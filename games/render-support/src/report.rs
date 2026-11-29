// SPDX-License-Identifier: GPL-3.0-only

use bevy::app::AppExit;
use bevy::ecs::message::MessageWriter;

pub use ftlproxy_report::{Outcome, to_json};

#[must_use]
pub fn exit_of(report: &impl Outcome) -> AppExit {
    if report.passed() {
        AppExit::Success
    } else {
        AppExit::error()
    }
}

pub fn end_run(report: &impl Outcome, exit: &mut MessageWriter<AppExit>) {
    println!("{}", to_json(report));
    let _id_unread_as_bevy_ends_the_app_on_any_exit = exit.write(exit_of(report));
}
