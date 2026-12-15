// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::num::NonZeroU32;

use ftlproxy_wire::Errno;

pub struct Table<T> {
    last_given_id: u32,
    by_id: HashMap<u32, T>,
}

impl<T> Default for Table<T> {
    fn default() -> Table<T> {
        Table {
            last_given_id: 0,
            by_id: HashMap::new(),
        }
    }
}

impl<T> Table<T> {
    /// # Errors
    ///
    /// Fails with `ENOMEM` once every id is given.
    pub fn insert(&mut self, value: T) -> Result<NonZeroU32, Errno> {
        let id = NonZeroU32::new(self.last_given_id.wrapping_add(1)).ok_or(Errno::ENOMEM)?;
        self.last_given_id = id.get();
        let _none_for_a_new_id = self.by_id.insert(id.get(), value);
        Ok(id)
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an id without a value.
    pub fn get(&self, id: u32) -> Result<&T, Errno> {
        self.by_id.get(&id).ok_or(Errno::ENOENT)
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an id without a value.
    pub fn get_mut(&mut self, id: u32) -> Result<&mut T, Errno> {
        self.by_id.get_mut(&id).ok_or(Errno::ENOENT)
    }

    pub fn remove(&mut self, id: u32) -> Option<T> {
        self.by_id.remove(&id)
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.by_id.values()
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.by_id.iter().map(|(&id, value)| (id, value))
    }
}
