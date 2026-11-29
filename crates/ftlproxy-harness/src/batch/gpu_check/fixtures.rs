// SPDX-License-Identifier: GPL-3.0-only

use toml::{Table, Value};

use super::declaration::Declaration;

pub(super) fn setup() -> Table {
    toml::toml! {
        kernel = "k7_2"
        memory = 1024
        cpus = 2
    }
}

pub(super) fn declaration(
    setup: Table,
    batches: Vec<Table>,
) -> Result<Declaration, toml::de::Error> {
    let mut declaration = setup;
    let _no_earlier_batches = declaration.insert("batches".into(), batches.into());
    Value::Table(declaration).try_into()
}

pub(super) fn batch(name: &str, closure: &str, residency: &str, plans: &[&str]) -> Table {
    Table::from_iter([
        ("name".to_owned(), name.into()),
        ("closure".to_owned(), closure.into()),
        ("residency".to_owned(), residency.into()),
        ("plans".to_owned(), plans.to_vec().into()),
    ])
}
