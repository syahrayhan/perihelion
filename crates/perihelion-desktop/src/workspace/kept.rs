//! A value per chat that is kept over a restart: the map in memory and what of
//! it the store has, so that only what changed is written.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use perihelion_core::ThreadId;
use perihelion_engine::Engine;
use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Debug)]
pub(super) struct Kept<V> {
    map: HashMap<ThreadId, V>,
    saved: HashMap<ThreadId, V>,
}

impl<V> Default for Kept<V> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            saved: HashMap::new(),
        }
    }
}

impl<V> Deref for Kept<V> {
    type Target = HashMap<ThreadId, V>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<V> DerefMut for Kept<V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.map
    }
}

impl<V: Clone + PartialEq + Serialize + DeserializeOwned> Kept<V> {
    /// Reads back what an earlier run stored under `prefix`, the values
    /// themselves unchanged in the store.
    pub fn load(&mut self, engine: &Engine, prefix: &str) -> Vec<(ThreadId, V)> {
        let kept = engine.store().settings_with_prefix(prefix);
        let found: Vec<_> = kept
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, raw)| {
                let id = ThreadId(key.strip_prefix(prefix)?.to_owned());
                Some((id, serde_json::from_str::<V>(&raw).ok()?))
            })
            .collect();
        self.saved.extend(found.iter().cloned());
        found
    }

    /// Writes what changed under `prefix`. A value `keep` refuses is removed.
    pub fn save(&mut self, engine: &Engine, prefix: &str, keep: impl Fn(&V) -> bool) {
        let wanted = || self.map.iter().filter(|(_, value)| keep(value));
        if wanted().count() == self.saved.len()
            && wanted().all(|(id, value)| self.saved.get(id) == Some(value))
        {
            return;
        }
        let store = engine.store();
        for (id, value) in wanted() {
            if self.saved.get(id) != Some(value)
                && let Ok(json) = serde_json::to_string(value)
                && let Err(error) = store.set_setting(&format!("{prefix}{id}"), &json)
            {
                log::warn!("saving {prefix}{id}: {error}");
            }
        }
        for id in self.saved.keys() {
            if !self.map.get(id).is_some_and(&keep)
                && let Err(error) = store.delete_setting(&format!("{prefix}{id}"))
            {
                log::warn!("removing {prefix}{id}: {error}");
            }
        }
        self.saved = wanted().map(|(id, v)| (id.clone(), v.clone())).collect();
    }
}
